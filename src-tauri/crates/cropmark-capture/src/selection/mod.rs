//! 平台无关选区引擎:输入事件状态机 + 合成场景描述。
//!
//! 引擎只消费物理像素坐标的输入事件,产出选区矩形、确认(Enter)/取消(Esc)
//! 语义与操作条/右键菜单动作;像素合成见 `composer`,文字绘制见 `text`。
//! 平台壳只负责创建置顶窗、转发输入事件(物理像素坐标)与呈现合成位图,
//! 不解释交互语义。所有坐标均为相对冻结帧的物理像素。

// 引擎的 crate 内消费者是后续平台壳任务(win/macos/linux shell);
// 本任务内仅测试引用,先整体豁免 dead_code,壳接入后移除。
#![allow(dead_code)]

pub mod composer;
pub(crate) mod icons;
mod snap_worker;
mod text;

pub use snap_worker::SnapWorker;

use std::sync::Mutex;
use std::time::Instant;

/// 选区历史回溯最大记录条数（R3：支持 `,` / `.` 步进复用最近 12 次选区）。
pub const SELECTION_HISTORY_CAP: usize = 12;

static SELECTION_HISTORY: Mutex<Vec<PhysicalRect>> = Mutex::new(Vec::new());

/// 将一次成功确认的选区写入近期选区历史（连续去重，最多保留 `SELECTION_HISTORY_CAP` 条）。
pub fn record_selection_history(rect: PhysicalRect) {
    if rect.width < MIN_SELECTION_SIZE || rect.height < MIN_SELECTION_SIZE {
        return;
    }
    let mut guard = SELECTION_HISTORY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.last().copied() == Some(rect) {
        return;
    }
    guard.push(rect);
    if guard.len() > SELECTION_HISTORY_CAP {
        let excess = guard.len() - SELECTION_HISTORY_CAP;
        guard.drain(..excess);
    }
}

/// 读取当前进程内近期选区历史快照（按时间由旧到新）。
pub fn selection_history_snapshot() -> Vec<PhysicalRect> {
    SELECTION_HISTORY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

use cropmark_imaging::annotate::{Annotation, Point, DEFAULT_COLOR};
use cropmark_core::geometry::{project_logical_rect_to_frame, MonitorGeom, PhysicalRect};
use crate::snap::{
    SnapCapability, SnapContext, SnapKind, SnapRequest, SnapResult, SnapStack, SnapStep,
};
use crate::windows_list::ListedWindow;
use composer::{ChromeMetrics, IntRect};

/// 选区最小可截尺寸(物理像素),对齐现 Windows 原生路径的 ≥2px。
pub const MIN_SELECTION_SIZE: u32 = 2;
/// 键盘微调步长:默认 1 物理像素,Shift 为 10。
pub const KEY_STEP: i32 = 1;
pub const KEY_STEP_LARGE: i32 = 10;
/// 拖动式标注草稿的最小边长(物理像素),与预览编辑器 `MIN_DRAW_SIZE` 对齐。
pub const MIN_DRAW_SIZE: i32 = 3;
/// R7:点击吸附与自由拖选的判别阈值(物理像素):按下后任一分量位移**超过**
/// 该值才放弃"点击确认高亮",阈值内的手抖仍按点击采纳高亮;与 Web 覆盖层
/// `SNAP_DRAG_THRESHOLD` 语义一致。
pub const SNAP_DRAG_THRESHOLD: i32 = 3;
/// 窗口模式跨平台双击时间阈值（毫秒）。
pub const WINDOW_DOUBLE_CLICK_MS: u64 = 380;
/// 窗口模式跨平台双击位移阈值（物理像素）。
pub const WINDOW_DOUBLE_CLICK_DIST: i32 = 6;

/// 选区即时标注工具(R5 注册表):与预览编辑器 `TOOL_REGISTRY` 同源;
/// 直线/画笔/模糊已并入箭头/荧光笔/马赛克,由 `ToolMode` 提供等效模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationTool {
    Arrow,
    Rect,
    Ellipse,
    Highlighter,
    Mosaic,
    Text,
    Number,
    Spotlight,
    Magnifier,
    Bubble,
    Sticker,
    Erase,
}

/// 合并工具的等效模式(R5):直线并入箭头、画笔并入荧光笔、模糊并入马赛克。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMode {
    Arrow,
    Line,
    Highlighter,
    Pen,
    Mosaic,
    Blur,
}

impl ToolMode {
    /// 所有模式(注册表声明的模式全集;「更多」面板的模式入口)。
    pub const ALL: [Self; 6] = [
        Self::Arrow,
        Self::Line,
        Self::Highlighter,
        Self::Pen,
        Self::Mosaic,
        Self::Blur,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Arrow => "arrow",
            Self::Line => "line",
            Self::Highlighter => "highlighter",
            Self::Pen => "pen",
            Self::Mosaic => "mosaic",
            Self::Blur => "blur",
        }
    }

    /// 所属的注册表工具(模式入口选中它)。
    pub fn tool(self) -> AnnotationTool {
        match self {
            Self::Arrow | Self::Line => AnnotationTool::Arrow,
            Self::Highlighter | Self::Pen => AnnotationTool::Highlighter,
            Self::Mosaic | Self::Blur => AnnotationTool::Mosaic,
        }
    }

    /// 「更多」面板/提示用的词条键(与既有工具名共用词条)。
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Arrow => "selection.tool.arrow",
            Self::Line => "selection.tool.line",
            Self::Highlighter => "selection.tool.highlighter",
            Self::Pen => "selection.tool.pen",
            Self::Mosaic => "selection.tool.mosaic",
            Self::Blur => "selection.tool.blur",
        }
    }
}

/// Linux evdev 键码 → 引擎逻辑键(Wayland 壳使用;Wayland `wl_keyboard.key`
/// 即 evdev keycode)。与 Windows VK / macOS keycode 映射保持同一工具集合。
pub fn logical_key_from_evdev(code: u32) -> Option<LogicalKey> {
    match code {
        1 => Some(LogicalKey::Escape),
        15 => Some(LogicalKey::Tab),
        28 => Some(LogicalKey::Enter),
        57 => Some(LogicalKey::Space),
        102 => Some(LogicalKey::Home),
        103 => Some(LogicalKey::ArrowUp),
        105 => Some(LogicalKey::ArrowLeft),
        106 => Some(LogicalKey::ArrowRight),
        107 => Some(LogicalKey::End),
        108 => Some(LogicalKey::ArrowDown),
        14 | 111 => Some(LogicalKey::Delete),
        30 => Some(LogicalKey::Tool(AnnotationTool::Arrow)),
        19 => Some(LogicalKey::Tool(AnnotationTool::Rect)),
        18 => Some(LogicalKey::Tool(AnnotationTool::Ellipse)),
        33 => Some(LogicalKey::CycleColorFormat),
        35 => Some(LogicalKey::Tool(AnnotationTool::Highlighter)),
        50 => Some(LogicalKey::Tool(AnnotationTool::Mosaic)),
        20 => Some(LogicalKey::Tool(AnnotationTool::Text)),
        49 => Some(LogicalKey::Tool(AnnotationTool::Number)),
        31 => Some(LogicalKey::Tool(AnnotationTool::Spotlight)),
        34 => Some(LogicalKey::Tool(AnnotationTool::Magnifier)),
        46 => Some(LogicalKey::CopyColor),
        32 => Some(LogicalKey::ToggleEyedropper),
        22 => Some(LogicalKey::ToggleRuler),
        51 => Some(LogicalKey::HistoryPrev),
        52 => Some(LogicalKey::HistoryNext),
        37 => Some(LogicalKey::Tool(AnnotationTool::Sticker)),
        45 => Some(LogicalKey::Tool(AnnotationTool::Erase)),
        38 => Some(LogicalKey::Mode(ToolMode::Line)),
        25 => Some(LogicalKey::Mode(ToolMode::Pen)),
        48 => Some(LogicalKey::Mode(ToolMode::Blur)),
        _ => None,
    }
}


/// Linux evdev 键码 → 可打印字符(US 布局回退)。Wayland 壳没有 xkbcommon
/// 依赖时用它支持选区文本框的基础 ASCII 输入;非 US 布局/IME 组合需后续
/// 接入输入法协议(记录为已知限制)。
pub fn evdev_text(code: u32, shift: bool) -> Option<char> {
    let (plain, shifted) = match code {
        2 => ('1', '!'),
        3 => ('2', '@'),
        4 => ('3', '#'),
        5 => ('4', '$'),
        6 => ('5', '%'),
        7 => ('6', '^'),
        8 => ('7', '&'),
        9 => ('8', '*'),
        10 => ('9', '('),
        11 => ('0', ')'),
        12 => ('-', '_'),
        13 => ('=', '+'),
        16 => ('q', 'Q'),
        17 => ('w', 'W'),
        18 => ('e', 'E'),
        19 => ('r', 'R'),
        20 => ('t', 'T'),
        21 => ('y', 'Y'),
        22 => ('u', 'U'),
        23 => ('i', 'I'),
        24 => ('o', 'O'),
        25 => ('p', 'P'),
        26 => ('[', '{'),
        27 => (']', '}'),
        30 => ('a', 'A'),
        31 => ('s', 'S'),
        32 => ('d', 'D'),
        33 => ('f', 'F'),
        34 => ('g', 'G'),
        35 => ('h', 'H'),
        36 => ('j', 'J'),
        37 => ('k', 'K'),
        38 => ('l', 'L'),
        39 => (';', ':'),
        40 => ('\'', '"'),
        41 => ('`', '~'),
        43 => ('\\', '|'),
        44 => ('z', 'Z'),
        45 => ('x', 'X'),
        46 => ('c', 'C'),
        47 => ('v', 'V'),
        48 => ('b', 'B'),
        49 => ('n', 'N'),
        50 => ('m', 'M'),
        51 => (',', '<'),
        52 => ('.', '>'),
        53 => ('/', '?'),
        57 => (' ', ' '),
        _ => return None,
    };
    Some(if shift { shifted } else { plain })
}

impl AnnotationTool {
    /// 注册表展示顺序(主行 6 + 「更多」6),与前端 `TOOL_REGISTRY` 一致。
    pub const ALL: [Self; 12] = [
        Self::Arrow,
        Self::Rect,
        Self::Ellipse,
        Self::Highlighter,
        Self::Mosaic,
        Self::Text,
        Self::Number,
        Self::Spotlight,
        Self::Magnifier,
        Self::Bubble,
        Self::Sticker,
        Self::Erase,
    ];

    /// 常驻统一横行主行的工具。
    pub const PRIMARY: [Self; 6] = [
        Self::Arrow,
        Self::Rect,
        Self::Ellipse,
        Self::Highlighter,
        Self::Mosaic,
        Self::Text,
    ];

    /// 收进「更多」展开行的工具。
    pub const MORE: [Self; 6] = [
        Self::Number,
        Self::Spotlight,
        Self::Magnifier,
        Self::Bubble,
        Self::Sticker,
        Self::Erase,
    ];

    /// 工具/开关/测试共用的稳定 id。
    pub fn id(self) -> &'static str {
        match self {
            Self::Arrow => "arrow",
            Self::Rect => "rect",
            Self::Ellipse => "ellipse",
            Self::Highlighter => "highlighter",
            Self::Mosaic => "mosaic",
            Self::Text => "text",
            Self::Number => "number",
            Self::Spotlight => "spotlight",
            Self::Magnifier => "magnifier",
            Self::Bubble => "bubble",
            Self::Sticker => "sticker",
            Self::Erase => "erase",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.id() == id)
    }

    /// 该工具声明的模式;无模式工具返回空表。
    pub fn modes(self) -> &'static [ToolMode] {
        match self {
            Self::Arrow => &[ToolMode::Arrow, ToolMode::Line],
            Self::Highlighter => &[ToolMode::Highlighter, ToolMode::Pen],
            Self::Mosaic => &[ToolMode::Mosaic, ToolMode::Blur],
            _ => &[],
        }
    }

    /// 默认模式(注册表首项);无模式工具返回 None。
    pub fn default_mode(self) -> Option<ToolMode> {
        self.modes().first().copied()
    }

    fn is_drag(self) -> bool {
        matches!(
            self,
            Self::Rect
                | Self::Ellipse
                | Self::Arrow
                | Self::Mosaic
                | Self::Spotlight
                | Self::Magnifier
                | Self::Bubble
                | Self::Erase
        )
    }

    fn is_freehand(self) -> bool {
        matches!(self, Self::Highlighter)
    }
}

/// 标注工具逐项开关。合并工具(line/pen/blur)不单列,其入口随
/// 保留工具(arrow/highlighter/mosaic)的开关出现/隐藏。
/// 主行默认只有常用项。序号、聚光灯、放大镜、气泡、贴纸、擦除默认出现在「更多」里。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolToggles {
    pub arrow: bool,
    pub rect: bool,
    pub ellipse: bool,
    pub highlighter: bool,
    pub mosaic: bool,
    pub text: bool,
    pub number: bool,
    pub spotlight: bool,
    pub magnifier: bool,
    pub bubble: bool,
    pub sticker: bool,
    pub erase: bool,
}

impl Default for ToolToggles {
    fn default() -> Self {
        Self {
            arrow: true,
            rect: true,
            ellipse: true,
            highlighter: true,
            mosaic: true,
            text: true,
            number: true,
            spotlight: true,
            magnifier: true,
            bubble: true,
            sticker: true,
            erase: true,
        }
    }
}

impl ToolToggles {
    pub fn enabled(self, tool: AnnotationTool) -> bool {
        match tool {
            AnnotationTool::Arrow => self.arrow,
            AnnotationTool::Rect => self.rect,
            AnnotationTool::Ellipse => self.ellipse,
            AnnotationTool::Highlighter => self.highlighter,
            AnnotationTool::Mosaic => self.mosaic,
            AnnotationTool::Text => self.text,
            AnnotationTool::Number => self.number,
            AnnotationTool::Spotlight => self.spotlight,
            AnnotationTool::Magnifier => self.magnifier,
            AnnotationTool::Bubble => self.bubble,
            AnnotationTool::Sticker => self.sticker,
            AnnotationTool::Erase => self.erase,
        }
    }
}

/// 标注样式与文本输入能力,由会话层按 `AnnotationDefaults` 与平台壳能力注入。
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationOptions {
    pub color: String,
    pub stroke_width: Option<f64>,
    pub text_size: Option<f64>,
    pub number_start: u32,
    /// 平台壳是否具备文本输入通道(Windows WM_CHAR/IME、macOS
    /// NSTextInputClient、Linux X11 XIM/直输)。为假时工具条不出现文字工具,
    /// 选择/确认/取消完全不受影响。
    pub text_input: bool,
}

impl Default for AnnotationOptions {
    fn default() -> Self {
        Self {
            color: DEFAULT_COLOR.into(),
            stroke_width: None,
            text_size: None,
            number_start: 1,
            text_input: false,
        }
    }
}

impl AnnotationOptions {
    fn color_rgba(&self) -> [u8; 4] {
        cropmark_imaging::annotate::parse_hex_color(&self.color).unwrap_or(cropmark_imaging::annotate::raster::STROKE)
    }
}

/// 撤销/重做栈条目:记录图元的增删及位置,重放即可双向恢复。
#[derive(Debug, Clone, PartialEq)]
enum AnnotationEdit {
    Add { index: usize, op: Annotation },
    Remove { index: usize, op: Annotation },
}

/// 取色器色值显示与复制格式（R2）：按 `F` 或空闲态 `Tab` 在 HEX / RGB / HSL 间循环。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorFormat {
    #[default]
    Hex,
    Rgb,
    Hsl,
}

impl ColorFormat {
    pub fn next(self) -> Self {
        match self {
            Self::Hex => Self::Rgb,
            Self::Rgb => Self::Hsl,
            Self::Hsl => Self::Hex,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hex => "HEX",
            Self::Rgb => "RGB",
            Self::Hsl => "HSL",
        }
    }
}

/// 选区内的文本编辑会话(未提交);`cursor` 为合法 UTF-8 字符边界字节索引，`preedit` 为 IME 组合串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub x: i32,
    pub y: i32,
    pub text: String,
    pub cursor: usize,
    pub preedit: String,
}

impl TextEdit {
    /// 将 `cursor` 钳制并回退至合法 UTF-8 字符边界。
    pub fn clamped_cursor(&self) -> usize {
        let mut idx = self.cursor.min(self.text.len());
        while idx > 0 && !self.text.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    /// 已提交文本（在光标处嵌入组合串），供合成器预览。
    pub fn display(&self) -> String {
        let c = self.clamped_cursor();
        let mut out = String::with_capacity(self.text.len() + self.preedit.len());
        out.push_str(&self.text[..c]);
        out.push_str(&self.preedit);
        out.push_str(&self.text[c..]);
        out
    }

    /// 光标之前的文本（含当前未提交组合串），供计算光标与 IME 候选窗精确行列位置。
    pub fn prefix_before_caret(&self) -> String {
        let c = self.clamped_cursor();
        let mut out = String::with_capacity(c + self.preedit.len());
        out.push_str(&self.text[..c]);
        out.push_str(&self.preedit);
        out
    }

    /// 在当前光标处插入文本并前移光标。
    pub fn insert(&mut self, snippet: &str) {
        self.preedit.clear();
        if snippet.is_empty() {
            return;
        }
        let c = self.clamped_cursor();
        self.text.insert_str(c, snippet);
        self.cursor = c + snippet.len();
    }

    /// 删除光标前一个 Unicode 字符；位于开头时无操作。
    pub fn backspace(&mut self) -> bool {
        let c = self.clamped_cursor();
        if c == 0 {
            self.cursor = 0;
            return false;
        }
        let prev = self.text[..c]
            .char_indices()
            .next_back()
            .map_or(0, |(idx, _)| idx);
        self.text.drain(prev..c);
        self.cursor = prev;
        true
    }

    pub fn move_left(&mut self) {
        let c = self.clamped_cursor();
        if c == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = self.text[..c]
            .char_indices()
            .next_back()
            .map_or(0, |(idx, _)| idx);
    }

    pub fn move_right(&mut self) {
        let c = self.clamped_cursor();
        if c >= self.text.len() {
            self.cursor = self.text.len();
            return;
        }
        if let Some(ch) = self.text[c..].chars().next() {
            self.cursor = c + ch.len_utf8();
        }
    }

    /// 移动光标到当前行首（最近一个 `\n` 之后或文本开头）。
    pub fn move_home(&mut self) {
        let c = self.clamped_cursor();
        self.cursor = self.text[..c].rfind('\n').map_or(0, |pos| pos + 1);
    }

    /// 移动光标到当前行尾（下一个 `\n` 之前或文本末尾）。
    pub fn move_end(&mut self) {
        let c = self.clamped_cursor();
        self.cursor = self.text[c..]
            .find('\n')
            .map_or(self.text.len(), |rel| c + rel);
    }
}

/// 合成器标注层:已确认图元 + 拖动草稿 + 文本编辑态 + 生效样式。
/// 引擎提供只读视图,壳不解释内容直接交给 `Composer` 绘制。
#[derive(Debug, Clone, Copy)]
pub struct AnnotationOverlay<'a> {
    pub annotations: &'a [Annotation],
    pub draft: Option<&'a Annotation>,
    pub tool: Option<AnnotationTool>,
    /// 当前工具的等效模式(合并工具);用于「更多」面板模式入口的选中态。
    pub mode: Option<ToolMode>,
    pub text: Option<&'a TextEdit>,
    /// 已确认图元的变更序号(合成器缓存失效键)。
    pub revision: u64,
    pub color: [u8; 4],
    pub text_size: f32,
    /// 平台壳文本输入能力(决定工具条是否含文字工具)。
    pub text_input: bool,
    pub options: &'a AnnotationOptions,
    pub magnifier_zoom: f64,
    pub spotlight_dim: f64,
    pub sticker_id: &'a str,
    pub erase_color: Option<&'a str>,
    /// R3: 选区像素标尺模式是否激活。
    pub ruler_active: bool,
    /// R3: 像素标尺手动拉线起止点（物理像素）；`None` 时走四向对比度边缘自动测距。
    pub ruler_line: Option<((i32, i32), (i32, i32))>,
    /// R3: 选定态临时取色放大镜是否激活（不与气泡 `C` 快捷键冲突）。
    pub eyedropper_active: bool,
    /// 覆盖层内短时复制反馈提示（避免全屏置顶选区壳盖住原生 Toast）。
    pub flash_badge: Option<&'a str>,
}

/// 选区壳能力集(默认全开);操作条/菜单动作集由此决定。
/// R19:旧功能入口开关(取字/贴图/复制/保存/放大镜/光标提示/即时标注)已按
/// 常开语义移除,运行时固定传入全开的 `default()`;R9:长截图与标注工具开关
/// 同样移除(工具默认全开,长截图由会话层固定注入 true)。字段作为壳/合成器的
/// 能力契约保留,合成器测试可构造子集验证动作集裁剪。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeatureFlags {
    pub ocr_entry: bool,
    pub pin_entry: bool,
    pub magnifier: bool,
    pub toolbar_copy: bool,
    pub toolbar_save: bool,
    /// 选区工具栏/窗口栏/右键菜单里的一键快速保存入口。
    pub toolbar_quick_save: bool,
    pub toolbar_pin: bool,
    pub cursor_hints: bool,
    /// R21:选区即时标注;关闭后选区不出现标注工具,`标注` 动作仍进预览编辑器。
    pub inline_annotation: bool,
    /// R1/R9:长截图入口;配置精简后常开,会话层固定传入 true。默认 false
    /// 仅作为壳/合成器能力契约(测试构造子集验证入口裁剪)。
    pub long_capture: bool,
    /// R3:录屏入口;由设置里的录屏开关门控(默认关闭),关闭时选区不出现
    /// 录屏动作,也不产生录制行为。
    pub recording: bool,
    /// 「更多」里的直线。关闭后不出现,快捷键也不切换到直线。
    pub mode_line: bool,
    /// 「更多」里的模糊。关闭后不出现,快捷键也不切换到模糊。
    pub mode_blur: bool,
    /// 「更多」里的识别二维码。
    pub qr_entry: bool,
    /// 「更多」里的像素标尺与快捷键(U)。
    pub ruler_entry: bool,
    /// 「更多」里的选定态取色器与快捷键(D)。
    pub eyedropper_entry: bool,
    /// 「更多」里的色值格式切换与快捷键(F/空闲 Tab)。
    pub color_format_entry: bool,
    /// 「更多」里的历史选区回溯与快捷键(,/.)。
    pub selection_history_entry: bool,
    /// R5/R19/R9:标注工具逐项开关(注册表 12 项);默认全开,关闭的工具
    /// 不进工具条/「更多」面板/快捷键,已创建标注的渲染与编辑不受影响。
    pub tools: ToolToggles,
    /// 录屏确认前把宽高向下收成偶数(MP4)。其它格式保持原样。
    pub record_even: bool,
    /// 这次录制实际使用的帧率。0 表示尺寸徽标不显示帧率。
    pub record_fps: u32,
    /// 录屏确认后、壳关闭前要保持矩形可见的延时。0 表示确认后直接开始。
    pub confirm_delay_ms: u64,
    /// 录屏确认要用的格式。有值时,开始录制前用 `RecordRegion::for_format` 校验。
    pub record_format: Option<cropmark_core::record::RecordFormat>,
    /// 整个壳是录屏入口:Enter 与「标注」也按录制区域校验。
    /// 普通区域里只是多一个录屏按钮时为 false。
    pub recording_entry: bool,
    /// 整帧工作区(Fullscreen):动作条直接列出取字/二维码,而不是只放
    /// 右键/「更多」菜单;由引擎在 `with_workspace` 中置位。
    pub workspace_bar: bool,
    /// R6:是否允许按 `Space` 在区域空闲态与窗口悬停态之间双向互切；
    /// 录屏与长截图模式禁用，默认开启。
    pub allow_window_switch: bool,
    /// R1/R2/R4:窗口截图默认阴影开关（初始由用户设置注入，运行中可按 `S` 切换）。
    pub window_shadow: bool,
    /// R6: 独立屏幕取色模式（启动即激活放大镜取色态，左键点击或按 C 直接复制色值）。
    pub start_eyedropper: bool,
}

impl Default for FeatureFlags {
    fn default() -> Self {
        Self {
            ocr_entry: true,
            pin_entry: true,
            magnifier: true,
            toolbar_copy: true,
            toolbar_save: true,
            toolbar_quick_save: true,
            toolbar_pin: true,
            cursor_hints: true,
            inline_annotation: true,
            // 默认不出现长截图入口:运行时由会话层固定注入 true(R9 常开)。
            long_capture: false,
            // 默认不出现录屏入口:运行时由会话层按设置开关注入(R3)。
            recording: false,
            mode_line: true,
            mode_blur: true,
            qr_entry: true,
            ruler_entry: true,
            eyedropper_entry: true,
            color_format_entry: true,
            selection_history_entry: true,
            tools: ToolToggles::default(),
            record_even: false,
            record_fps: 0,
            confirm_delay_ms: 0,
            record_format: None,
            recording_entry: false,
            workspace_bar: false,
            allow_window_switch: true,
            window_shadow: true,
            start_eyedropper: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleKind {
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
}

/// 边缘拉伸的命中边(边线 ±EDGE_HIT_RADIUS);拖动=沿该边法向轴 resize。
/// 新增命中类型,不改变既有 8 向 Handle 语义(角/边中手柄优先)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    North,
    East,
    South,
    West,
}

/// 光标提示:平台壳据此切换系统光标(Windows 壳在 WM_SETCURSOR 消费)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorHint {
    Crosshair,
    Move,
    ResizeNS,
    ResizeEW,
    ResizeNWSE,
    ResizeNESW,
    /// chrome 可点击元素(图标轨按钮/菜单项):手型。
    Pointer,
    /// 放大镜面板上方(只读区):默认箭头。
    Arrow,
}

impl CursorHint {
    fn for_handle(kind: HandleKind) -> Self {
        match kind {
            HandleKind::North | HandleKind::South => Self::ResizeNS,
            HandleKind::East | HandleKind::West => Self::ResizeEW,
            HandleKind::NorthWest | HandleKind::SouthEast => Self::ResizeNWSE,
            HandleKind::NorthEast | HandleKind::SouthWest => Self::ResizeNESW,
        }
    }

    fn for_edge(edge: EdgeKind) -> Self {
        match edge {
            EdgeKind::North | EdgeKind::South => Self::ResizeNS,
            EdgeKind::East | EdgeKind::West => Self::ResizeEW,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalKey {
    Enter,
    Escape,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    /// 取色快捷键(平台壳把 C 键映射到这里)。
    CopyColor,
    /// 即时标注:工具快捷键(A/R/E/H/M/T/N/S/G/K/X,与预览编辑器注册表一致);
    /// 按下即进入标注模式并选中该工具。
    Tool(AnnotationTool),
    /// 即时标注:合并工具的等效模式快捷键(L=直线、P=画笔、B=模糊);
    /// 按下即选中所属工具并切换到该模式。
    Mode(ToolMode),
    /// 即时标注:撤销(Ctrl+Z)。
    Undo,
    /// 即时标注:重做(Ctrl+Y / Ctrl+Shift+Z)。
    Redo,
    /// 即时标注文本退格/删除(Backspace/Delete)。
    Delete,
    /// 窗口模式重叠穿透(Tab / Shift+Tab)。
    Tab,
    /// R6:区域空闲态 ↔ 窗口悬停态无缝切换(Space)。
    Space,
    /// R5:打开/关闭跨屏窗口速搜抽屉(Cmd/Ctrl+K)。
    WindowPicker,
    /// R4/R5:快捷复制(Cmd/Ctrl+C)。
    CopyAction,
    /// R4/R5:快捷保存(Cmd/Ctrl+S)。
    SaveAction,
    /// R2:放大镜取色格式循环切换（F 键，HEX / RGB / HSL）。
    CycleColorFormat,
    /// R2:内联文本光标行首（Home）。
    Home,
    /// R2:内联文本光标行尾（End）。
    End,
    /// R2:内联文本粘贴（Cmd/Ctrl+V）。
    PasteAction,
    /// R3:选区历史回溯上一条（`,`）。
    HistoryPrev,
    /// R3:选区历史回溯下一条（`.`）。
    HistoryNext,
    /// R3:切换选区像素标尺模式（`U`）。
    ToggleRuler,
    /// R3:切换选定态独立取色放大镜（`D`）。
    ToggleEyedropper,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionAction {
    Copy,
    Save,
    /// R2: 一键快速保存（按默认目录与命名模板静默落盘，不弹文件框）。
    QuickSave,
    Pin,
    Annotate,
    Ocr,
    /// R4:识别选区内的二维码,结果交工作区覆盖层展示,不自动复制/打开。
    Qr,
    Cancel,
    /// 复制放大镜当前指向像素的色值文本。
    CopyColor,
    /// 即时标注工具切换/撤销/重做/删除:由引擎内部消费,平台壳不解释
    /// (`EngineOutcome` 不会把这类动作交给会话层)。
    Tool(AnnotationTool),
    /// 合并工具的等效模式入口(直线/画笔/模糊):选中所属工具并切换模式。
    Mode(ToolMode),
    Undo,
    Redo,
    Delete,
    /// 标注模式「更多」:展开/收起其余工具(仅引擎内部消费)。
    More,
    /// R1 手动滚动长截图:以当前选区开始滚动会话(R9 去门控常开;壳能力集
    /// 仍可用 `long_capture` 裁剪入口以支持测试子集)。
    LongCapture,
    /// R3 录屏:以当前选区开始录制会话,由设置里的录屏开关门控(默认关闭)。
    Recording,
    /// R7: 切换选区像素标尺模式（`U`），由引擎内部消费。
    ToggleRuler,
    /// R7: 切换选定态独立取色放大镜（`D`），由引擎内部消费。
    ToggleEyedropper,
    /// R7: 回溯上一个历史选区（`,`），由引擎内部消费。
    HistoryPrev,
    /// R7: 前进到下一个历史选区（`.`），由引擎内部消费。
    HistoryNext,
    /// R7: 切换放大镜取色格式 HEX / RGB / HSL（`F`），由引擎内部消费。
    CycleColorFormat,
}

/// 一次输入事件的处理结果;除 `None` 外都意味着需要重新合成并呈现。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineOutcome {
    Redraw,
    /// Enter:确认当前选区(物理像素矩形)。
    Confirmed(PhysicalRect),
    /// Esc:取消整个会话(菜单打开时同样优先取消会话)。
    Cancelled,
    /// 操作条/右键菜单/取色快捷键动作,由平台壳执行并结束或反馈。
    Action(SelectionAction),
    /// Window 工作区:点击/回车确认窗口候选索引;壳按
    /// `workspace_windows()[index]` 取 id 转成 `WorkspaceOutcome::Window`,
    /// 会话层沿用既有 `confirm_window` 契约重新抓取该窗口。
    WindowSelected(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    PointerMove {
        x: i32,
        y: i32,
    },
    LeftDown {
        x: i32,
        y: i32,
    },
    LeftUp {
        x: i32,
        y: i32,
    },
    RightDown {
        x: i32,
        y: i32,
    },
    Key {
        key: LogicalKey,
        shift: bool,
    },
    /// 文本输入(WM_CHAR 直入或 IME 已提交结果)。
    Text(String),
    /// IME 组合串更新(未提交);空串表示组合结束。
    Composition(String),
    /// R7 滚轮:在命中栈的父子层级间切换高亮。`delta > 0` 为向上滚
    /// (父级方向,更外层窗口),`delta < 0` 为向下滚(子级方向,更深控件);
    /// 无命中栈/非悬停态时忽略。
    Wheel {
        delta: i32,
    },
    /// R2:修饰键状态同步（Shift 比例/正方形锁定、Ctrl/Alt 方向键调边）。
    ModifiersChanged {
        shift: bool,
        ctrl: bool,
        alt: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineState {
    /// 尚未拖出选区(光标移动,放大镜可用)。
    Idle,
    /// 按住左键拖出新选区。
    Dragging { anchor_x: i32, anchor_y: i32 },
    /// 已有选区:手柄调整/整体移动/键盘微调/操作条/右键菜单/Enter 确认。
    Selected,
    /// 拖动手柄调整大小。
    Adjusting { handle: HandleKind },
    /// 拖动选区边线沿单轴调整大小(EdgeResize)。
    AdjustingEdge { edge: EdgeKind },
    /// 拖动选区内部整体移动。origin 是按下时的选区,每次移动用
    /// `origin + (cursor - grab)` 重算,不能把位移叠到已移动的选区上。
    Moving {
        origin: PhysicalRect,
        grab_x: i32,
        grab_y: i32,
    },
    /// 右键菜单打开。
    Menu,
    /// 操作条/菜单项按下未松开:等 LeftUp 且仍命中同一动作才触发。
    /// 若在 LeftDown 就拆掉覆盖层,鼠标尚未松开,点击会穿透到下方置顶窗。
    PressingChrome { action: SelectionAction },
    /// 标注工具拖动绘制中(起点为 anchor,草稿在 `draft`)。
    Drawing { anchor_x: i32, anchor_y: i32 },
}

/// 合成器输入:由引擎当前状态派生的一帧静态场景。
#[derive(Debug, Clone, Copy)]
pub struct Scene {
    pub selection: Option<PhysicalRect>,
    pub cursor: (i32, i32),
    /// 坐标是否来自真实指针。无效时合成器不画放大镜、读数和高亮徽标。
    pub cursor_valid: bool,
    pub flags: FeatureFlags,
    /// 统一横条可见(有效选区固定后的单一 chrome)。
    pub toolbar_visible: bool,
    pub menu_open: bool,
    pub menu_anchor: (i32, i32),
    /// 「更多」面板展开(收进的动作列表可见)。
    pub more_open: bool,
    /// R7:当前悬停吸附高亮(冻结帧物理像素);仅尚无选区、悬停在窗口/控件
    /// 边界上时存在。尺寸徽标随它更新,点击采纳为选区。
    pub snap_highlight: Option<PhysicalRect>,
    /// R7:当前悬停吸附目标的语义类型(窗口/控件);用于高亮视觉区分与徽标前缀。
    pub snap_kind: Option<SnapKind>,
    /// 菜单/「更多」列表内部滚动。绘制与命中共用。
    pub menu_scroll: i32,
    /// R2:放大镜当前激活的色值格式（HEX / RGB / HSL）。
    pub color_format: ColorFormat,
}

/// 覆盖层会话的工作区形态(ADR-2)。
///
/// - `Region`:既有区域框选,确认后进入工作区预览/动作;
/// - `Window`:冻结帧上悬停/点击/回车选择一个已列出的窗口,返回窗口 id,
///   会话层按原 `confirm_window` 契约重新抓取该窗口;
/// - `Fullscreen`:冻结帧即已定画面,整帧作为选区并直接显示动作条与即时
///   标注,不再提供裁剪/移动手柄(与 Web 工作区 `fixed` 语义一致)。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WorkspaceMode {
    #[default]
    Region,
    Window,
    Fullscreen,
    /// 录屏入口:仍按区域框选,但壳按 `FeatureFlags::recording_entry` 验证
    /// 录制格式并在确认后交回录制会话。与区域模式共用同一引擎状态机。
    Recording,
}

impl WorkspaceMode {
    pub fn is_region(self) -> bool {
        matches!(self, Self::Region | Self::Recording)
    }

    pub fn is_window(self) -> bool {
        self == Self::Window
    }

    /// 整帧已定、选区不可再调整的工作区(fullscreen)。
    pub fn is_fixed(self) -> bool {
        self == Self::Fullscreen
    }
}

/// 窗口截图最终出口（R4 / R5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowExit {
    Preview,
    Copy,
    Save,
    QuickSave,
    Pin,
    Ocr,
    Qr,
}

/// 窗口确认动作：携带目标窗口索引、出口类型与当前阴影开关状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowAction {
    pub index: usize,
    pub exit: WindowExit,
    pub include_shadow: bool,
}

/// 窗口速搜抽屉关闭时的退回目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerReturn {
    Hover,
    Locked(usize),
}

/// 窗口速搜抽屉状态（R5）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowPickerState {
    pub query: String,
    pub composition: String,
    pub selected: usize,
    pub scroll: usize,
    pub hovered_row: Option<usize>,
    pub return_state: PickerReturn,
}

/// 窗口模式子状态（R3 / R4 / R5）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowSubState {
    Hover,
    Locked(usize),
    Picker(WindowPickerState),
}

/// 窗口锁定态浮动动作条按钮（R4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowBarButton {
    Copy,
    Save,
    QuickSave,
    Pin,
    Preview,
    Ocr,
    Qr,
    ShadowToggle,
}

/// 底部 Window HUD 可点击项（R3 / R5 / R6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowHudButton {
    ShadowToggle,
    AllWindows,
    SwitchToRegion,
    Cancel,
}

/// 窗口速搜抽屉底部快捷出口（R5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowPickerAction {
    Copy,
    Save,
    Pin,
    Preview,
    ShadowToggle,
    Close,
}

/// 窗口速搜抽屉只读渲染快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowPickerOverlay {
    pub query: String,
    pub composition: String,
    pub filtered: Vec<usize>,
    pub selected: usize,
    pub scroll: usize,
    pub hovered_row: Option<usize>,
}

/// 合成器窗口模式只读视图（R3 / R4 / R5）。
#[derive(Debug, Clone)]
pub struct WindowOverlay<'a> {
    pub windows: &'a [WorkspaceWindow],
    pub focused: Option<usize>,
    pub locked: bool,
    pub overlap_stack: Option<(usize, usize)>,
    pub shadow_enabled: bool,
    pub allow_region_switch: bool,
    pub picker: Option<WindowPickerOverlay>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowPressTarget {
    Window(usize),
    Bar(WindowBarButton),
    Hud(WindowHudButton),
    PickerRow(usize),
    PickerAction(WindowPickerAction),
    PickerOutside,
}

/// 工作区窗口候选:保留全部显示器上的窗口元数据（跨屏窗 `rect = None`）,
/// 供聚光灯聚焦、信息胶囊与跨屏速搜抽屉共用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceWindow {
    pub id: String,
    pub app_name: String,
    pub title: String,
    pub monitor_id: String,
    pub monitor_label: String,
    pub raw_width: u32,
    pub raw_height: u32,
    /// 当前冻结帧内物理像素坐标(非负,已裁进冻结帧)；跨屏窗口为 `None`。
    pub rect: Option<PhysicalRect>,
}

impl WorkspaceWindow {
    /// 主标签：优先应用名，缺失时回退窗口标题。
    pub fn primary_label(&self) -> &str {
        let app = self.app_name.trim();
        if !app.is_empty() {
            app
        } else {
            self.title.trim()
        }
    }

    /// 次级标题：标题非空且不同于主标签时返回。
    pub fn secondary_title(&self) -> Option<&str> {
        let title = self.title.trim();
        if title.is_empty() || title == self.primary_label() {
            None
        } else {
            Some(title)
        }
    }

    /// 可读显示尺寸：优先窗口原始物理尺寸，缺省回退帧内矩形尺寸。
    pub fn dimensions(&self) -> (u32, u32) {
        if self.raw_width > 0 && self.raw_height > 0 {
            (self.raw_width, self.raw_height)
        } else if let Some(rect) = self.rect {
            (rect.width, rect.height)
        } else {
            (self.raw_width, self.raw_height)
        }
    }

    /// 可读名称：优先标题，标题为空时回退应用名。
    pub fn display_name(&self) -> &str {
        let title = self.title.trim();
        if !title.is_empty() {
            title
        } else {
            self.app_name.trim()
        }
    }
}

/// 一次覆盖层会话的输入:工作区形态 + 窗口候选。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceRequest {
    pub mode: WorkspaceMode,
    pub windows: Vec<WorkspaceWindow>,
}

impl WorkspaceRequest {
    pub fn region() -> Self {
        Self::default()
    }

    pub fn fullscreen() -> Self {
        Self {
            mode: WorkspaceMode::Fullscreen,
            windows: Vec::new(),
        }
    }

    pub fn recording() -> Self {
        Self {
            mode: WorkspaceMode::Recording,
            windows: Vec::new(),
        }
    }

    /// 按目标显示器几何把平台窗口列表投影为帧内物理像素候选。
    /// 保留**全部显示器**上的窗口：与目标冻结帧相交的窗口填充 `rect: Some(...)`，
    /// 跨屏窗口保留 `rect: None` 与 `app_name`/`monitor_label`，供速搜抽屉与跨屏抓取使用。
    pub fn from_listed_on_monitor(
        mode: WorkspaceMode,
        listed: &[ListedWindow],
        monitor: &MonitorGeom,
        frame: (u32, u32),
    ) -> Self {
        let frame_w = i64::from(frame.0);
        let frame_h = i64::from(frame.1);
        let monitor_logical = monitor.top_origin_logical_rect();
        let mut windows = Vec::with_capacity(listed.len());
        for window in listed {
            let rect = if let Some(bounds) = window.logical_bounds {
                project_logical_rect_to_frame(bounds, monitor_logical, frame.0, frame.1)
            } else {
                let left = (i64::from(window.x) - i64::from(monitor.physical_x)).max(0);
                let top = (i64::from(window.y) - i64::from(monitor.physical_y)).max(0);
                let right = (i64::from(window.x) - i64::from(monitor.physical_x)
                    + i64::from(window.width))
                .min(frame_w);
                let bottom = (i64::from(window.y) - i64::from(monitor.physical_y)
                    + i64::from(window.height))
                .min(frame_h);
                if right - left < 1 || bottom - top < 1 {
                    None
                } else {
                    Some(PhysicalRect {
                        x: left as u32,
                        y: top as u32,
                        width: (right - left) as u32,
                        height: (bottom - top) as u32,
                    })
                }
            };
            windows.push(WorkspaceWindow {
                id: window.id.clone(),
                app_name: window.app_name.clone(),
                title: window.title.clone(),
                monitor_id: window.monitor_id.clone(),
                monitor_label: window.monitor_label.clone(),
                raw_width: window.width,
                raw_height: window.height,
                rect,
            });
        }
        Self { mode, windows }
    }

    /// 把平台窗口列表(屏幕物理像素,z 序自顶向下)换算成帧坐标候选。
    /// 保留全部显示器窗口：落在当前帧外的跨屏窗 `rect = None`，跨越帧边界的窗口按帧裁剪。
    pub fn from_listed(
        mode: WorkspaceMode,
        listed: &[ListedWindow],
        origin: (i32, i32),
        frame: (u32, u32),
    ) -> Self {
        let frame_w = i64::from(frame.0);
        let frame_h = i64::from(frame.1);
        let mut windows = Vec::with_capacity(listed.len());
        for window in listed {
            let left = i64::from(window.x) - i64::from(origin.0);
            let top = i64::from(window.y) - i64::from(origin.1);
            let right = left + i64::from(window.width);
            let bottom = top + i64::from(window.height);
            let left = left.max(0);
            let top = top.max(0);
            let right = right.min(frame_w);
            let bottom = bottom.min(frame_h);
            let rect = if right - left < 1 || bottom - top < 1 {
                None
            } else {
                Some(PhysicalRect {
                    x: left as u32,
                    y: top as u32,
                    width: (right - left) as u32,
                    height: (bottom - top) as u32,
                })
            };
            windows.push(WorkspaceWindow {
                id: window.id.clone(),
                app_name: window.app_name.clone(),
                title: window.title.clone(),
                monitor_id: window.monitor_id.clone(),
                monitor_label: window.monitor_label.clone(),
                raw_width: window.width,
                raw_height: window.height,
                rect,
            });
        }
        Self { mode, windows }
    }
}

#[derive(Debug, Clone)]
pub struct SelectionEngine {
    width: u32,
    height: u32,
    flags: FeatureFlags,
    state: EngineState,
    selection: Option<PhysicalRect>,
    cursor: (i32, i32),
    /// 首帧前没有指针消息时为 false，避免把 (0,0) 当成真实热点。
    cursor_valid: bool,
    menu_anchor: (i32, i32),
    /// 冻结帧 DPI 缩放:全部 chrome(菜单/操作条/徽标/手柄)与放大镜面板
    /// 尺寸/命中共用同一份派生来源(ChromeMetrics),默认 1.0。
    scale: f32,
    /// 即时标注:已确认图元(坐标相对冻结帧物理像素)。
    annotations: Vec<Annotation>,
    /// 撤销/重做栈(与预览编辑器同构的 add/remove 动作)。
    undo: Vec<AnnotationEdit>,
    redo: Vec<AnnotationEdit>,
    /// 当前工具;None = 选择/移动模式。
    tool: Option<AnnotationTool>,
    /// 合并工具当前模式(仅 arrow/highlighter/mosaic 有值)。
    modes: ActiveModes,
    /// 拖动中的草稿(未入栈)。
    draft: Option<Annotation>,
    /// 气泡工具绘制后等待输入文本的图元索引(文本编辑会话落回该图元)。
    bubble_edit: Option<usize>,
    /// 「更多」面板展开(收进的动作列表可见)。
    more_open: bool,
    options: AnnotationOptions,
    /// 文本编辑会话;有值时键盘输入进入文本框而不是选择交互。
    text_edit: Option<TextEdit>,
    /// 已确认图元变更序号:合成器缓存以它 + 选区矩形为失效键。
    revision: u64,
    /// 已注入吸附。命中只在 `SnapWorker` 上执行,引擎不调用 provider。
    snap_enabled: bool,
    /// 会话开始时在调用线程取一次的能力;worker 不重新判定。
    snap_capability: Option<SnapCapability>,
    /// 壳尚未取走的最新查询。新的光标覆盖旧请求。
    pending_snap: Option<SnapRequest>,
    /// 已发出的最新代际。应用结果时必须与它一致。
    snap_generation: u64,
    /// 当前代际对应的光标。同一光标不重复发请求。
    snap_cursor: Option<(i32, i32)>,
    /// R7:当前光标处的命中栈(自最深控件到顶层窗口);悬停态之外为空。
    snap_stack: SnapStack,
    /// R7:当前高亮层级(0 = 最深控件;越大越外层),仅在栈非空时有意义。
    snap_index: usize,
    /// R7:按下左键时记录的高亮区域;松开前未拖动则采纳为选区(点击确认)。
    snap_click: Option<PhysicalRect>,
    /// 非悬停态到达、且代际与光标当时仍匹配的结果。未形成选区再决定写入或丢弃。
    /// 不回填已经开始的这次 `snap_click`。
    held_snap: Option<SnapResult>,
    /// 按下之后光标离开过请求点。未形成选区时丢掉保留结果并重新入队。
    snap_gesture_moved: bool,
    menu_scroll: i32,
    /// 录屏区域放不进格式时的说明。壳取走后提示用户,不结束选区。
    notice: Option<String>,
    magnifier_zoom: f64,
    spotlight_dim: f64,
    sticker_id: String,
    erase_color: Option<String>,
    /// 工作区形态(ADR-2);默认 Region,保持既有区域选择行为。
    workspace_mode: WorkspaceMode,
    /// 工作区窗口候选(全显示器窗口，跨屏窗 `rect = None`，z 序自顶向下)。
    workspace_windows: Vec<WorkspaceWindow>,
    /// 当前悬停/键盘选中的窗口索引(Window 模式 Hover 态)。
    workspace_hovered: Option<usize>,
    /// 窗口模式子状态（Hover / Locked / Picker）。
    window_sub_state: WindowSubState,
    /// 窗口模式按下目标（松开仍在同一目标才触发）。
    window_press: Option<WindowPressTarget>,
    /// 窗口阴影开关当前状态（按 `S` 或点击按钮实时切换）。
    window_shadow: bool,
    /// 待壳层持久化回调的阴影开关变更。
    pending_window_shadow_change: Option<bool>,
    /// 窗口确认动作载荷（配合 `EngineOutcome::WindowSelected(index)` 供 T3 壳层读取出口与阴影）。
    pending_window_action: Option<WindowAction>,
    /// 窗口候选是否已加载（从 Region 按 Space 首次切入 Window 时触发懒加载）。
    windows_loaded: bool,
    /// 待壳层执行 `load_windows` 懒加载窗口列表的标记。
    pending_windows_load: bool,
    /// 跨平台双击判定记录：(上次点击时间戳 ms, 点击坐标, 目标窗口索引)。
    last_window_click: Option<(u64, (i32, i32), usize)>,
    /// 区域选区内部最近一次原地点击（时间 ms + 光标坐标），用于支持选区内双击快捷复制。
    last_region_click: Option<(u64, (i32, i32))>,
    /// 滚轮/Tab 重叠穿透时的光标锚点：在其微抖动死区内移动不立即弹回最上层窗口。
    window_cycle_anchor: Option<(i32, i32)>,
    /// 引擎创建时刻（用于跨平台双击间隔计时）。
    created_at: Instant,
    /// 测试可注入时钟（毫秒）；生产环境恒为 None。
    test_clock_ms: Option<u64>,
    /// Fullscreen 工作区:整帧选区不可移动/缩放,也不绘制裁剪 chrome。
    workspace_fixed: bool,
    /// R2:当前放大镜色值格式（HEX / RGB / HSL）。
    color_format: ColorFormat,
    /// R2:当前修饰键状态（Shift 锁定正方形/纵横比，Ctrl/Alt 键盘调边）。
    modifiers: KeyModifiers,
    /// R2:开始角点缩放前的原始选区，供 Shift 锁定纵横比计算基准比例。
    adjust_origin: Option<PhysicalRect>,
    /// R3:本次会话可见的近期选区历史（最多 12 条，由旧到新）。
    selection_history: Vec<PhysicalRect>,
    /// R3:选区历史回溯游标（指向 `selection_history` 中的当前回放项）。
    history_cursor: Option<usize>,
    /// R3:像素标尺模式开关。
    ruler_active: bool,
    /// R3:像素标尺手动拉线起止点（物理像素）。
    ruler_line: Option<((i32, i32), (i32, i32))>,
    /// R3:像素标尺正在左键拉线中。
    ruler_dragging: bool,
    /// R3:选定态独立取色放大镜开关（允许在已选定状态下临时吸色且不与气泡 C 键冲突）。
    eyedropper_active: bool,
    /// 覆盖层顶部短时反馈胶囊（取色/标尺复制时直接显示在选区顶层）。
    flash_badge: Option<(String, std::time::Instant)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct KeyModifiers {
    shift: bool,
    ctrl: bool,
    alt: bool,
}

/// 合并工具的当前模式;无模式工具的 `mode_for` 返回 None。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveModes {
    arrow: ToolMode,
    highlighter: ToolMode,
    mosaic: ToolMode,
}

impl Default for ActiveModes {
    fn default() -> Self {
        Self {
            arrow: ToolMode::Arrow,
            highlighter: ToolMode::Highlighter,
            mosaic: ToolMode::Mosaic,
        }
    }
}

impl ActiveModes {
    fn mode_for(self, tool: AnnotationTool) -> Option<ToolMode> {
        match tool {
            AnnotationTool::Arrow => Some(self.arrow),
            AnnotationTool::Highlighter => Some(self.highlighter),
            AnnotationTool::Mosaic => Some(self.mosaic),
            _ => None,
        }
    }

    fn set(self, mode: ToolMode) -> Self {
        let mut modes = self;
        match mode.tool() {
            AnnotationTool::Arrow => modes.arrow = mode,
            AnnotationTool::Highlighter => modes.highlighter = mode,
            AnnotationTool::Mosaic => modes.mosaic = mode,
            _ => {}
        }
        modes
    }
}

impl SelectionEngine {
    pub fn new(width: u32, height: u32, flags: FeatureFlags) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
            flags,
            state: EngineState::Idle,
            selection: None,
            cursor: (0, 0),
            cursor_valid: false,
            menu_anchor: (0, 0),
            scale: 1.0,
            annotations: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            tool: None,
            modes: ActiveModes::default(),
            draft: None,
            bubble_edit: None,
            more_open: false,
            options: AnnotationOptions::default(),
            text_edit: None,
            revision: 0,
            snap_enabled: false,
            snap_capability: None,
            pending_snap: None,
            snap_generation: 0,
            snap_cursor: None,
            snap_stack: SnapStack::empty(),
            snap_index: 0,
            snap_click: None,
            held_snap: None,
            snap_gesture_moved: false,
            menu_scroll: 0,
            notice: None,
            magnifier_zoom: cropmark_imaging::annotate::DEFAULT_MAGNIFIER_ZOOM,
            spotlight_dim: cropmark_imaging::annotate::DEFAULT_SPOTLIGHT_DIM,
            sticker_id: cropmark_imaging::annotate::stickers::STICKERS
                .first()
                .map(|(id, _)| (*id).to_string())
                .unwrap_or_default(),
            erase_color: None,
            workspace_mode: WorkspaceMode::Region,
            workspace_windows: Vec::new(),
            workspace_hovered: None,
            window_sub_state: WindowSubState::Hover,
            window_press: None,
            window_shadow: flags.window_shadow,
            pending_window_shadow_change: None,
            pending_window_action: None,
            windows_loaded: false,
            pending_windows_load: false,
            last_window_click: None,
            last_region_click: None,
            window_cycle_anchor: None,
            created_at: Instant::now(),
            test_clock_ms: None,
            workspace_fixed: false,
            color_format: ColorFormat::Hex,
            modifiers: KeyModifiers::default(),
            adjust_origin: None,
            selection_history: selection_history_snapshot(),
            history_cursor: None,
            ruler_active: false,
            ruler_line: None,
            ruler_dragging: false,
            eyedropper_active: flags.start_eyedropper,
            flash_badge: None,
        }
    }

    /// 注入确定性选区历史队列（供单测或外部会话初始化），自动截断至最多 `SELECTION_HISTORY_CAP` 条。
    pub fn with_selection_history(mut self, mut history: Vec<PhysicalRect>) -> Self {
        if history.len() > SELECTION_HISTORY_CAP {
            let excess = history.len() - SELECTION_HISTORY_CAP;
            history.drain(..excess);
        }
        self.selection_history = history;
        self.history_cursor = None;
        self
    }

    /// R3:像素标尺模式是否处于激活态。
    pub fn ruler_active(&self) -> bool {
        self.ruler_active
    }

    /// R3:像素标尺手动拉线起止点（物理像素）。
    pub fn ruler_line(&self) -> Option<((i32, i32), (i32, i32))> {
        self.ruler_line
    }

    /// R3:选定态独立取色放大镜是否处于激活态。
    pub fn eyedropper_active(&self) -> bool {
        self.eyedropper_active
    }

    /// 当前冻结帧 DPI 缩放倍率。
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// 配置工作区形态(ADR-2):Window 悬停/锁定/速搜窗口,Fullscreen 整帧已定。
    /// Region 保持既有行为;Shell 在构造后立即调用。
    pub fn with_workspace(mut self, request: WorkspaceRequest) -> Self {
        self.workspace_mode = request.mode;
        self.windows_loaded =
            request.mode == WorkspaceMode::Window || !request.windows.is_empty();
        self.workspace_windows = request.windows;
        self.workspace_hovered = None;
        self.window_sub_state = WindowSubState::Hover;
        self.window_press = None;
        self.pending_window_action = None;
        self.pending_windows_load = false;
        self.last_window_click = None;
        self.window_cycle_anchor = None;
        self.workspace_fixed = request.mode.is_fixed();
        if self.workspace_fixed {
            self.flags.workspace_bar = true;
            self.selection = Some(PhysicalRect {
                x: 0,
                y: 0,
                width: self.width,
                height: self.height,
            });
            self.state = EngineState::Selected;
        }
        self
    }

    /// 注入初始窗口阴影开关状态（同时同步 `flags.window_shadow`）。
    pub fn with_window_shadow(mut self, enabled: bool) -> Self {
        self.window_shadow = enabled;
        self.flags.window_shadow = enabled;
        self
    }

    /// 当前窗口阴影开关状态。
    pub fn window_shadow(&self) -> bool {
        self.window_shadow
    }

    /// 取走阴影开关变动事件（供 T3 壳层调用持久化回调）。
    pub fn take_window_shadow_change(&mut self) -> Option<bool> {
        self.pending_window_shadow_change.take()
    }

    /// 取走按 Space 懒加载全屏窗口候选的请求（供 T3 壳层调用 `load_windows`）。
    pub fn take_pending_windows_load(&mut self) -> bool {
        std::mem::take(&mut self.pending_windows_load)
    }

    /// 注入按需懒加载得到的全显示器窗口候选并立即刷新当前悬停。
    pub fn set_workspace_windows(&mut self, windows: Vec<WorkspaceWindow>) {
        self.workspace_windows = windows;
        self.windows_loaded = true;
        self.pending_windows_load = false;
        if self.workspace_mode == WorkspaceMode::Window {
            match &mut self.window_sub_state {
                WindowSubState::Hover => {
                    self.refresh_workspace_hover();
                }
                WindowSubState::Locked(idx) => {
                    if *idx >= self.workspace_windows.len() {
                        self.window_sub_state = WindowSubState::Hover;
                        self.refresh_workspace_hover();
                    }
                }
                WindowSubState::Picker(picker) => {
                    picker.selected = 0;
                    picker.scroll = 0;
                    picker.hovered_row = None;
                }
            }
        }
    }

    pub fn workspace_mode(&self) -> WorkspaceMode {
        self.workspace_mode
    }

    pub fn workspace_windows(&self) -> &[WorkspaceWindow] {
        &self.workspace_windows
    }

    /// 当前聚光灯高亮窗口索引：Hover 取悬停窗、Locked 取锁定窗、Picker 取当前选中且在屏内窗。
    pub fn workspace_hovered(&self) -> Option<usize> {
        if self.workspace_mode != WorkspaceMode::Window {
            return None;
        }
        match &self.window_sub_state {
            WindowSubState::Hover => self.workspace_hovered,
            WindowSubState::Locked(idx) => (*idx < self.workspace_windows.len()).then_some(*idx),
            WindowSubState::Picker(_) => self.picker_selected_window_index().filter(|idx| {
                self.workspace_windows
                    .get(*idx)
                    .is_some_and(|w| w.rect.is_some())
            }),
        }
    }

    pub fn window_sub_state(&self) -> &WindowSubState {
        &self.window_sub_state
    }

    pub fn picker_open(&self) -> bool {
        self.workspace_mode == WorkspaceMode::Window
            && matches!(self.window_sub_state, WindowSubState::Picker(_))
    }

    /// 统一文本输入门控（ADR-4 / R8）：选区文字标注或窗口速搜抽屉打开时返回 true。
    pub fn accepts_text_input(&self) -> bool {
        self.text_edit.is_some() || self.picker_open()
    }

    /// 当前活跃文本输入通道（文字标注或窗口速搜抽屉）的已提交文本。
    pub fn committed_text(&self) -> Option<&str> {
        if let Some(edit) = self.text_edit.as_ref() {
            return Some(&edit.text);
        }
        if self.workspace_mode == WorkspaceMode::Window {
            if let WindowSubState::Picker(picker) = &self.window_sub_state {
                return Some(&picker.query);
            }
        }
        None
    }

    /// 当前活跃文本输入通道（文字标注或窗口速搜抽屉）的 IME 组合串（preedit）。
    pub fn preedit_text(&self) -> Option<&str> {
        if let Some(edit) = self.text_edit.as_ref() {
            return Some(&edit.preedit);
        }
        if self.workspace_mode == WorkspaceMode::Window {
            if let WindowSubState::Picker(picker) = &self.window_sub_state {
                return Some(&picker.composition);
            }
        }
        None
    }

    /// 当前活跃文本输入通道的行高（物理像素），供平台壳定位 IME 候选窗。
    pub fn active_text_line_height(&self) -> f32 {
        if self.text_edit.is_some() {
            return self.resolved_text_size();
        }
        if self.picker_open() {
            return (15.0 * self.metrics().scale).round().max(12.0);
        }
        self.resolved_text_size()
    }

    /// 读取最近一次窗口确认动作（出口类型 + 阴影状态）。
    pub fn window_action(&self) -> Option<WindowAction> {
        self.pending_window_action
    }

    /// 取走最近一次窗口确认动作。
    pub fn take_window_action(&mut self) -> Option<WindowAction> {
        self.pending_window_action.take()
    }

    /// 是否允许通过 `Space` 在区域空闲态与窗口悬停态之间双向互切（录屏/长截图禁用）。
    pub fn can_switch_workspace_mode(&self) -> bool {
        self.flags.allow_window_switch
            && !self.flags.recording_entry
            && !self.workspace_fixed
            && self.workspace_mode != WorkspaceMode::Recording
            && self.workspace_mode != WorkspaceMode::Fullscreen
            && !(self.flags.long_capture
                && !self.flags.toolbar_copy
                && !self.flags.toolbar_save
                && !self.flags.inline_annotation)
    }

    /// 窗口模式下当前光标处重叠窗口栈位置 `(1-based, total)`；非悬停态或无重叠时为 None。
    pub fn overlap_stack_under_cursor(&self) -> Option<(usize, usize)> {
        if self.workspace_mode != WorkspaceMode::Window
            || !matches!(self.window_sub_state, WindowSubState::Hover)
            || !self.cursor_valid
        {
            return None;
        }
        let under = self.on_screen_windows_at(self.cursor.0, self.cursor.1);
        if under.len() <= 1 {
            return None;
        }
        let hovered = self.workspace_hovered?;
        let pos = under.iter().position(|&idx| idx == hovered)?;
        Some((pos + 1, under.len()))
    }

    /// 速搜抽屉当前过滤后的窗口索引列表（保持 Z 序）。
    pub fn picker_filtered_indices(&self) -> Vec<usize> {
        let WindowSubState::Picker(picker) = &self.window_sub_state else {
            return Vec::new();
        };
        Self::filter_windows(&self.workspace_windows, &picker.query)
    }

    /// 供 `Composer` 使用的窗口模式只读视图。
    pub fn window_overlay(&self) -> Option<WindowOverlay<'_>> {
        if self.workspace_mode != WorkspaceMode::Window {
            return None;
        }
        let picker = match &self.window_sub_state {
            WindowSubState::Picker(state) => {
                let filtered = Self::filter_windows(&self.workspace_windows, &state.query);
                let selected = if filtered.is_empty() {
                    0
                } else {
                    state.selected.min(filtered.len() - 1)
                };
                Some(WindowPickerOverlay {
                    query: state.query.clone(),
                    composition: state.composition.clone(),
                    filtered,
                    selected,
                    scroll: state.scroll,
                    hovered_row: state.hovered_row,
                })
            }
            _ => None,
        };
        Some(WindowOverlay {
            windows: &self.workspace_windows,
            focused: self.workspace_hovered(),
            locked: matches!(self.window_sub_state, WindowSubState::Locked(_)),
            overlap_stack: self.overlap_stack_under_cursor(),
            shadow_enabled: self.window_shadow,
            allow_region_switch: self.can_switch_workspace_mode(),
            picker,
        })
    }

    #[cfg(test)]
    pub fn set_test_clock_ms(&mut self, ms: u64) {
        self.test_clock_ms = Some(ms);
    }

    fn now_ms(&self) -> u64 {
        self.test_clock_ms
            .unwrap_or_else(|| self.created_at.elapsed().as_millis() as u64)
    }

    pub fn workspace_fixed(&self) -> bool {
        self.workspace_fixed
    }

    /// 注入冻结帧 DPI 缩放:全部 chrome 的尺寸与命中(菜单/操作条/徽标/手柄)
    /// 随 scale 派生;不注入时按 1.0。
    pub fn with_scale(mut self, scale: f64) -> Self {
        self.scale = if scale.is_finite() && scale > 0.25 {
            (scale as f32).min(4.0)
        } else {
            1.0
        };
        self
    }

    /// 注入标注样式与文本输入能力(会话层按 `AnnotationDefaults` 提供)。
    pub fn with_annotation_options(mut self, options: AnnotationOptions) -> Self {
        self.options = options;
        self
    }

    /// 记录平台能力。不在调用线程执行命中;壳取走 `take_snap_request`
    /// 交给 `SnapWorker`,`apply_snap_result` 只接受当前代际与光标。
    /// 未注入时悬停高亮为空,自由框选与像素微调不受影响。
    pub fn with_snap(
        mut self,
        provider: &'static dyn crate::snap::SnapProvider,
        _context: SnapContext,
    ) -> Self {
        self.snap_capability = Some(provider.capability());
        self.snap_enabled = true;
        self
    }

    /// 当前平台元素检测能力(会话开始时缓存的那一次)。
    pub fn snap_capability(&self) -> Option<SnapCapability> {
        self.snap_capability
    }

    /// 取走最新的吸附请求。没有新光标时返回 None。
    pub fn take_snap_request(&mut self) -> Option<SnapRequest> {
        self.pending_snap.take()
    }

    /// 应用 worker 结果。代际不是最新或光标已变时丢弃。
    /// 代际与光标仍匹配但不是悬停态时先保留;回到 Idle 且整段手势都没移动,
    /// 再写入栈。不回填这次按下的 `snap_click`。栈有变化时返回 true。
    pub fn apply_snap_result(&mut self, result: SnapResult) -> bool {
        if !self.snap_enabled
            || result.generation != self.snap_generation
            || result.cursor != self.cursor
        {
            return false;
        }
        if self.state != EngineState::Idle {
            self.held_snap = Some(result);
            return false;
        }
        self.commit_snap_stack(result.stack)
    }

    fn commit_snap_stack(&mut self, stack: SnapStack) -> bool {
        self.held_snap = None;
        if stack == self.snap_stack {
            return false;
        }
        self.snap_stack = stack;
        self.snap_index = self.snap_stack.default_index().unwrap_or(0);
        true
    }

    /// R7:当前命中栈(悬停态之外为空)。
    pub fn snap_stack(&self) -> &SnapStack {
        &self.snap_stack
    }

    /// R7:当前高亮区域(帧坐标);无高亮时为 None。
    pub fn snap_highlight(&self) -> Option<PhysicalRect> {
        if self.workspace_mode == WorkspaceMode::Window {
            return self
                .workspace_hovered()
                .and_then(|index| self.workspace_windows.get(index))
                .and_then(|window| window.rect);
        }
        if self.state != EngineState::Idle || !self.snap_enabled {
            return None;
        }
        self.snap_stack.frame_rect(self.snap_index)
    }

    /// R7:当前悬停吸附目标的层级类型(窗口/控件);无高亮时为 None。
    pub fn snap_kind(&self) -> Option<SnapKind> {
        if self.workspace_mode == WorkspaceMode::Window {
            return self
                .workspace_hovered()
                .and_then(|index| self.workspace_windows.get(index))
                .filter(|window| window.rect.is_some())
                .map(|_| SnapKind::Window);
        }
        if self.state != EngineState::Idle || !self.snap_enabled {
            return None;
        }
        self.snap_stack.frame_rect(self.snap_index)?;
        self.snap_stack.get(self.snap_index).map(|hit| hit.kind)
    }

    /// 已确认图元(相对冻结帧物理像素)。
    pub fn annotations(&self) -> &[Annotation] {
        &self.annotations
    }

    /// 当前工具(None = 选择/移动模式)。
    pub fn tool(&self) -> Option<AnnotationTool> {
        self.tool
    }

    /// 「更多」面板是否展开。
    pub fn more_open(&self) -> bool {
        self.more_open
    }

    /// 统一横条是否可见:有效选区固定后(含按按钮)恒为单条横条。
    /// 初次拖出/手柄调整/整体移动期间隐藏(Snipaste/macOS 通行做法),
    /// 松开后按可用空间重新选边出现,避免拖动时横条跳动占位。
    fn toolbar_visible(&self) -> bool {
        if self.workspace_mode == WorkspaceMode::Window {
            // 窗口选择阶段只在冻结帧上高亮候选,不出现动作条;选中窗口后由
            // 会话层按既有 `confirm_window` 契约抓取并进入工作区。
            return false;
        }
        matches!(
            self.state,
            EngineState::Selected | EngineState::PressingChrome { .. }
        ) && self.selection.is_some()
            && !composer::toolbar_buttons(self.flags, self.options.text_input).is_empty()
    }

    /// 文本编辑会话(壳据此定位 IME 候选窗)。
    pub fn text_edit(&self) -> Option<&TextEdit> {
        self.text_edit.as_ref()
    }

    /// 文本光标左上角(引擎物理像素);支持选区文字标注与窗口速搜抽屉搜索框，无编辑会话时为 None。
    pub fn text_caret(&self) -> Option<(i32, i32)> {
        if let Some(edit) = self.text_edit.as_ref() {
            let prefix = edit.prefix_before_caret();
            let (dx, dy) = text::caret_offset_in_multiline(&prefix, self.resolved_text_size());
            return Some((edit.x + dx.ceil() as i32, edit.y + dy.round() as i32));
        }
        if self.workspace_mode == WorkspaceMode::Window {
            if let WindowSubState::Picker(picker) = &self.window_sub_state {
                return Some(composer::window_picker_caret(
                    self.metrics(),
                    self.size(),
                    &picker.query,
                    &picker.composition,
                ));
            }
        }
        None
    }

    /// R2:当前放大镜激活的色值格式（HEX / RGB / HSL）。
    pub fn color_format(&self) -> ColorFormat {
        self.color_format
    }

    /// 设置选区覆盖层顶部短时反馈文案（例如复制色值或标尺读数），1.5 秒后自动淡出。
    pub fn set_flash_badge(&mut self, text: impl Into<String>) {
        self.flash_badge = Some((
            text.into(),
            std::time::Instant::now() + std::time::Duration::from_millis(1500),
        ));
    }

    /// 放大镜当前是否处于可见状态（与 `composer::magnifier_visible` 同源判定）。
    fn magnifier_visible(&self) -> bool {
        if !self.cursor_valid || !self.flags.magnifier {
            return false;
        }
        if self.eyedropper_active && self.workspace_mode != WorkspaceMode::Window {
            return true;
        }
        !self.workspace_fixed
            && self.workspace_mode != WorkspaceMode::Window
            && !self.toolbar_visible()
            && self.state != EngineState::Menu
            && !self.more_open
            && !matches!(self.state, EngineState::Selected | EngineState::Drawing { .. })
    }

    /// 生效字号:与预览 `textSize()` 同规则(基础档位 × max(DPI, 长边/1920),
    /// 下限 10),保证选区标注与预览编辑器字号一致。
    fn resolved_text_size(&self) -> f32 {
        let base = self.options.text_size.unwrap_or(28.0);
        let dpi = f64::from(self.scale).max(1.0);
        let longest = f64::from(self.width.max(self.height));
        (base * dpi.max(longest / 1920.0)).max(22.0).round() as f32
    }

    /// 合成器标注层视图(图元/草稿/工具/文本/样式同源)。
    pub fn annotation_overlay(&self) -> AnnotationOverlay<'_> {
        AnnotationOverlay {
            annotations: &self.annotations,
            draft: self.draft.as_ref(),
            tool: self.tool,
            mode: self.tool.and_then(|tool| self.modes.mode_for(tool)),
            text: self.text_edit.as_ref(),
            revision: self.revision,
            color: self.options.color_rgba(),
            text_size: self.resolved_text_size(),
            text_input: self.options.text_input,
            options: &self.options,
            magnifier_zoom: self.magnifier_zoom,
            spotlight_dim: self.spotlight_dim,
            sticker_id: &self.sticker_id,
            erase_color: self.erase_color.as_deref(),
            ruler_active: self.ruler_active,
            ruler_line: self.ruler_line,
            eyedropper_active: self.eyedropper_active,
            flash_badge: self
                .flash_badge
                .as_ref()
                .filter(|(_, until)| *until > std::time::Instant::now())
                .map(|(text, _)| text.as_str()),
        }
    }

    /// 当前 chrome 尺寸派生(布局/绘制/命中共用;ADR-15)。
    pub(crate) fn metrics(&self) -> ChromeMetrics {
        ChromeMetrics::for_scale(self.scale)
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn flags(&self) -> FeatureFlags {
        self.flags
    }

    pub fn state(&self) -> &EngineState {
        &self.state
    }

    pub fn selection(&self) -> Option<PhysicalRect> {
        self.selection
    }

    pub fn cursor(&self) -> (i32, i32) {
        self.cursor
    }

    pub fn cursor_valid(&self) -> bool {
        self.cursor_valid
    }

    /// 首帧呈现前写入已知指针。坐标钳制进帧内并标为有效，不查询吸附；
    /// 窗口模式下立即刷新聚光灯悬停命中，确保首帧即亮起鼠标下方的窗口。
    pub fn seed_cursor(&mut self, x: i32, y: i32) {
        self.adopt_cursor(x, y);
        if self.workspace_mode == WorkspaceMode::Window {
            self.refresh_workspace_hover();
        }
    }

    pub fn menu_anchor(&self) -> (i32, i32) {
        self.menu_anchor
    }

    /// 指定点的光标提示:chrome 优先于选区几何——菜单打开时菜单项(手型)
    /// 优先;放大镜面板(箭头)恒判定;统一横条/「更多」面板可见时按钮(手型)
    /// 优先;其后才是手柄/边→resize 箭头、选区内部→move、其他→crosshair。
    /// 拖动手柄/边/移动期间保持对应提示。光标尚未有效时固定十字。
    pub fn cursor_for(&self, x: i32, y: i32) -> CursorHint {
        if self.workspace_mode == WorkspaceMode::Window {
            return self.window_cursor_for(x, y);
        }
        // R24:关闭光标提示后所有位置(手柄/边/内部/chrome/空白)固定十字,
        // 三种壳(Windows/macOS/X11)都从本函数取提示,无需各自分支。
        // 未知光标同样回退十字:此时没有放大镜可悬停,也不能把 (0,0) 当热点。
        if !self.flags.cursor_hints || !self.cursor_valid {
            return CursorHint::Crosshair;
        }
        match self.state {
            EngineState::Adjusting { handle } => CursorHint::for_handle(handle),
            EngineState::AdjustingEdge { edge } => CursorHint::for_edge(edge),
            EngineState::Moving { .. } => CursorHint::Move,
            EngineState::PressingChrome { .. } => CursorHint::Pointer,
            EngineState::Menu => {
                if self.hit_menu(x, y).is_some() {
                    return CursorHint::Pointer;
                }
                CursorHint::Crosshair
            }
            EngineState::Selected => {
                // 选区确定后隐藏放大镜，工具、菜单和标注区域直接命中。
                // 与 on_left_down 一致:面板在横条之上,先判面板。
                if self.hit_more_panel(x, y).is_some() {
                    return CursorHint::Pointer;
                }
                if let Some(chip) = self.hit_style(x, y) {
                    return if matches!(chip, composer::StyleChip::NumberValue) {
                        CursorHint::Arrow
                    } else {
                        CursorHint::Pointer
                    };
                }
                if self.toolbar_visible() && self.hit_toolbar(x, y).is_some() {
                    return CursorHint::Pointer;
                }
                if let Some(selection) = self.selection {
                    let interior = IntRect::from(selection).contains(x, y);
                    if self.tool.is_some() && interior {
                        return CursorHint::Crosshair;
                    }
                    if let Some(handle) = composer::handle_hit(self.metrics(), selection, x, y) {
                        return CursorHint::for_handle(handle);
                    }
                    if let Some(edge) = composer::edge_hit(self.metrics(), selection, x, y) {
                        return CursorHint::for_edge(edge);
                    }
                    if interior {
                        return CursorHint::Move;
                    }
                }
                CursorHint::Crosshair
            }
            EngineState::Drawing { .. } => CursorHint::Crosshair,
            EngineState::Idle | EngineState::Dragging { .. } => {
                if self.flags.magnifier
                    && composer::magnifier_hit(self.cursor, self.size(), self.scale, x, y)
                {
                    return CursorHint::Arrow;
                }
                CursorHint::Crosshair
            }
        }
    }

    /// 当前状态对应的合成场景。
    pub fn scene(&self) -> Scene {
        Scene {
            selection: self.selection,
            cursor: self.cursor,
            cursor_valid: self.cursor_valid,
            flags: FeatureFlags {
                magnifier: self.flags.magnifier
                    && self.workspace_mode != WorkspaceMode::Window
                    && !(self.tool.is_some() && self.selection.is_some()),
                window_shadow: self.window_shadow,
                allow_window_switch: self.can_switch_workspace_mode(),
                ..self.flags
            },
            toolbar_visible: self.toolbar_visible(),
            menu_open: self.state == EngineState::Menu,
            menu_anchor: self.menu_anchor,
            more_open: self.more_open,
            snap_highlight: self.snap_highlight(),
            snap_kind: self.snap_kind(),
            menu_scroll: self.menu_scroll,
            color_format: self.color_format,
        }
    }

    pub fn handle_event(&mut self, event: InputEvent) -> EngineOutcome {
        let outcome = match event {
            InputEvent::PointerMove { x, y } => {
                self.note_hover_cursor(x, y);
                if self.ruler_active && self.ruler_dragging {
                    if let Some((start, _)) = self.ruler_line {
                        self.ruler_line = Some((start, self.cursor));
                    }
                    EngineOutcome::Redraw
                } else {
                    self.update_drag();
                    EngineOutcome::Redraw
                }
            }
            InputEvent::LeftDown { x, y } => {
                self.note_hover_cursor(x, y);
                self.on_left_down()
            }
            InputEvent::LeftUp { x, y } => {
                self.adopt_cursor(x, y);
                self.on_left_up()
            }
            InputEvent::RightDown { x, y } => {
                self.adopt_cursor(x, y);
                self.on_right_down()
            }
            InputEvent::Key { key, shift } => self.on_key(key, shift),
            InputEvent::Text(text) => {
                if self.picker_open() {
                    self.insert_picker_text(&text);
                } else {
                    self.insert_text(&text);
                }
                EngineOutcome::Redraw
            }
            InputEvent::Composition(text) => {
                if self.picker_open() {
                    self.set_picker_composition(text);
                } else if let Some(edit) = self.text_edit.as_mut() {
                    edit.preedit = text;
                }
                EngineOutcome::Redraw
            }
            InputEvent::Wheel { delta } => self.on_wheel(delta),
            InputEvent::ModifiersChanged { shift, ctrl, alt } => {
                let prev_shift = self.modifiers.shift;
                self.modifiers = KeyModifiers { shift, ctrl, alt };
                if prev_shift != shift
                    && matches!(
                        self.state,
                        EngineState::Dragging { .. } | EngineState::Adjusting { .. }
                    )
                {
                    self.update_drag();
                }
                EngineOutcome::Redraw
            }
        };
        if !self.workspace_fixed {
            match outcome {
                EngineOutcome::Confirmed(rect) => record_selection_history(rect),
                EngineOutcome::Action(
                    SelectionAction::Copy
                    | SelectionAction::Save
                    | SelectionAction::QuickSave
                    | SelectionAction::Pin
                    | SelectionAction::Annotate
                    | SelectionAction::Ocr
                    | SelectionAction::Qr
                    | SelectionAction::LongCapture
                    | SelectionAction::Recording,
                ) => {
                    if let Some(rect) = self.selection {
                        record_selection_history(rect);
                    }
                }
                _ => {}
            }
        }
        outcome
    }

    /// 悬停态更新光标:移出当前高亮矩形时立刻清空,并只记录查询请求。
    /// 不调用 provider。拖动/选区中不发请求,避免过时结果盖住新手势。
    fn note_hover_cursor(&mut self, x: i32, y: i32) {
        let prev_cursor = self.cursor;
        let was_valid = self.cursor_valid;
        self.adopt_cursor(x, y);
        if self.workspace_mode == WorkspaceMode::Window {
            let moved = !was_valid || self.cursor != prev_cursor;
            self.on_window_pointer_move(moved);
            return;
        }
        self.drop_highlight_if_cursor_left();
        self.queue_snap_request();
    }

    /// Window 工作区指针移动：悬停态仅在实际移动或光标移出当前高亮窗时更新最上层命中
    /// （保护滚轮/Tab 穿透后微抖动死区内的原地点击锁定），速搜抽屉态同步悬停行。
    fn on_window_pointer_move(&mut self, moved: bool) {
        match &mut self.window_sub_state {
            WindowSubState::Hover => {
                let hovered_still_contains = self
                    .workspace_hovered
                    .and_then(|idx| self.workspace_windows.get(idx))
                    .and_then(|w| w.rect)
                    .is_some_and(|rect| IntRect::from(rect).contains(self.cursor.0, self.cursor.1));
                if let Some(anchor) = self.window_cycle_anchor {
                    let within_deadzone = (self.cursor.0 - anchor.0).abs() <= SNAP_DRAG_THRESHOLD
                        && (self.cursor.1 - anchor.1).abs() <= SNAP_DRAG_THRESHOLD;
                    if hovered_still_contains && within_deadzone {
                        return;
                    }
                    self.window_cycle_anchor = None;
                }
                if moved || !hovered_still_contains {
                    self.refresh_workspace_hover();
                }
            }
            WindowSubState::Locked(_) => {}
            WindowSubState::Picker(_) => {
                let hit = self.hit_picker_row(self.cursor.0, self.cursor.1);
                if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
                    picker.hovered_row = hit;
                }
            }
        }
    }

    /// Window 工作区:悬停到窗口时更新候选索引(顺序即 z 序,首个命中为
    /// 最上层);空白处清空。Fullscreen/Region 不改变命中栈。
    fn refresh_workspace_hover(&mut self) {
        if self.workspace_mode != WorkspaceMode::Window {
            return;
        }
        self.window_cycle_anchor = None;
        self.workspace_hovered = self.workspace_window_at(self.cursor.0, self.cursor.1);
    }

    fn workspace_window_at(&self, x: i32, y: i32) -> Option<usize> {
        self.workspace_windows.iter().position(|window| {
            window
                .rect
                .is_some_and(|rect| IntRect::from(rect).contains(x, y))
        })
    }

    fn on_screen_windows_at(&self, x: i32, y: i32) -> Vec<usize> {
        self.workspace_windows
            .iter()
            .enumerate()
            .filter(|(_, window)| {
                window
                    .rect
                    .is_some_and(|rect| IntRect::from(rect).contains(x, y))
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn all_on_screen_windows(&self) -> Vec<usize> {
        self.workspace_windows
            .iter()
            .enumerate()
            .filter(|(_, window)| window.rect.is_some())
            .map(|(index, _)| index)
            .collect()
    }

    /// 光标处重叠窗口(自顶向下)的层级切换;返回是否变化。
    /// `wrap = true` 用于 Tab / Shift+Tab 循环穿透；`wrap = false` 用于滚轮端点钳制。
    fn cycle_workspace_hover(&mut self, delta: i32, wrap: bool) -> bool {
        if self.workspace_mode != WorkspaceMode::Window
            || !matches!(self.window_sub_state, WindowSubState::Hover)
            || delta == 0
        {
            return false;
        }
        let mut candidates = self.on_screen_windows_at(self.cursor.0, self.cursor.1);
        if candidates.len() <= 1 && wrap {
            candidates = self.all_on_screen_windows();
        }
        if candidates.len() <= 1 {
            if let Some(&only) = candidates.first() {
                if self.workspace_hovered != Some(only) {
                    self.workspace_hovered = Some(only);
                    return true;
                }
            }
            return false;
        }
        let current = self
            .workspace_hovered
            .and_then(|hovered| candidates.iter().position(|index| *index == hovered))
            .unwrap_or(0);
        // 向上滚(delta > 0) = 更上层窗口(索引变小);向下滚(delta < 0) = 更深层窗口(索引变大)。
        let len = candidates.len();
        let next = if wrap {
            if delta > 0 {
                (current + len - 1) % len
            } else {
                (current + 1) % len
            }
        } else {
            let step = if delta > 0 { -1 } else { 1 };
            (current as i32 + step).clamp(0, len as i32 - 1) as usize
        };
        let target = candidates[next];
        let changed = self.workspace_hovered != Some(target);
        self.workspace_hovered = Some(target);
        if self.cursor_valid {
            self.window_cycle_anchor = Some(self.cursor);
        }
        changed
    }

    /// 触发窗口最终出口动作：记录 `WindowAction` 并保持 `EngineOutcome::WindowSelected(index)` 兼容。
    fn finish_window_action(&mut self, index: usize, exit: WindowExit) -> EngineOutcome {
        if index >= self.workspace_windows.len() {
            return EngineOutcome::Redraw;
        }
        self.pending_window_action = Some(WindowAction {
            index,
            exit,
            include_shadow: self.window_shadow,
        });
        EngineOutcome::WindowSelected(index)
    }

    fn toggle_window_shadow(&mut self) -> EngineOutcome {
        self.window_shadow = !self.window_shadow;
        self.flags.window_shadow = self.window_shadow;
        self.pending_window_shadow_change = Some(self.window_shadow);
        EngineOutcome::Redraw
    }

    fn open_window_picker(&mut self, return_state: PickerReturn) {
        self.window_press = None;
        self.last_window_click = None;
        self.window_sub_state = WindowSubState::Picker(WindowPickerState {
            query: String::new(),
            composition: String::new(),
            selected: 0,
            scroll: 0,
            hovered_row: None,
            return_state,
        });
    }

    fn close_window_picker(&mut self) {
        let return_state = match &self.window_sub_state {
            WindowSubState::Picker(picker) => picker.return_state,
            _ => return,
        };
        self.window_press = None;
        self.window_sub_state = match return_state {
            PickerReturn::Hover => {
                self.refresh_workspace_hover();
                WindowSubState::Hover
            }
            PickerReturn::Locked(idx) if idx < self.workspace_windows.len() => {
                WindowSubState::Locked(idx)
            }
            PickerReturn::Locked(_) => {
                self.refresh_workspace_hover();
                WindowSubState::Hover
            }
        };
    }

    fn switch_region_to_window(&mut self) -> EngineOutcome {
        if !self.can_switch_workspace_mode() {
            return EngineOutcome::Redraw;
        }
        self.workspace_mode = WorkspaceMode::Window;
        self.window_sub_state = WindowSubState::Hover;
        self.window_press = None;
        self.last_window_click = None;
        self.clear_snap();
        if !self.windows_loaded {
            self.pending_windows_load = true;
        }
        self.refresh_workspace_hover();
        EngineOutcome::Redraw
    }

    fn switch_window_to_region(&mut self) -> EngineOutcome {
        if !self.can_switch_workspace_mode() {
            return EngineOutcome::Redraw;
        }
        self.workspace_mode = WorkspaceMode::Region;
        self.window_sub_state = WindowSubState::Hover;
        self.workspace_hovered = None;
        self.window_press = None;
        self.last_window_click = None;
        self.state = EngineState::Idle;
        self.selection = None;
        self.snap_cursor = None;
        self.queue_snap_request();
        EngineOutcome::Redraw
    }

    fn filter_windows(windows: &[WorkspaceWindow], query: &str) -> Vec<usize> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return (0..windows.len()).collect();
        }
        let tokens: Vec<String> = trimmed
            .split_whitespace()
            .map(|token| token.to_lowercase())
            .collect();
        windows
            .iter()
            .enumerate()
            .filter(|(_, window)| {
                let haystack = format!(
                    "{} {} {}",
                    window.app_name, window.title, window.monitor_label
                )
                .to_lowercase();
                tokens.iter().all(|token| haystack.contains(token.as_str()))
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn picker_selected_window_index(&self) -> Option<usize> {
        let WindowSubState::Picker(picker) = &self.window_sub_state else {
            return None;
        };
        let filtered = Self::filter_windows(&self.workspace_windows, &picker.query);
        if filtered.is_empty() {
            return None;
        }
        Some(filtered[picker.selected.min(filtered.len() - 1)])
    }

    fn insert_picker_text(&mut self, text: &str) {
        let filtered_text: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
            picker.composition.clear();
            if !filtered_text.is_empty() {
                picker.query.push_str(&filtered_text);
                picker.selected = 0;
                picker.scroll = 0;
                picker.hovered_row = None;
            }
        }
    }

    fn set_picker_composition(&mut self, composition: String) {
        if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
            picker.composition = composition;
        }
    }

    fn window_hud_layout(&self) -> composer::WindowHud {
        composer::window_hud(
            self.metrics(),
            self.size(),
            self.window_shadow,
            self.can_switch_workspace_mode(),
        )
    }

    fn window_action_bar_layout(&self, locked_idx: usize) -> Option<composer::WindowActionBar> {
        let rect = self.workspace_windows.get(locked_idx)?.rect?;
        let hud = self.window_hud_layout();
        Some(composer::window_action_bar(
            self.metrics(),
            rect,
            self.size(),
            self.flags,
            self.window_shadow,
            Some(hud.panel),
        ))
    }

    fn window_picker_layout(&self) -> Option<composer::WindowPickerLayout> {
        let WindowSubState::Picker(picker) = &self.window_sub_state else {
            return None;
        };
        let total = Self::filter_windows(&self.workspace_windows, &picker.query).len();
        Some(composer::window_picker_layout(
            self.metrics(),
            self.size(),
            total,
            picker.scroll,
            self.window_shadow,
            self.flags,
        ))
    }

    fn hit_window_hud(&self, x: i32, y: i32) -> Option<WindowHudButton> {
        if self.picker_open() {
            return None;
        }
        self.window_hud_layout()
            .buttons
            .into_iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(button, _)| button)
    }

    fn hit_window_action_bar(&self, x: i32, y: i32) -> Option<WindowBarButton> {
        let WindowSubState::Locked(idx) = self.window_sub_state else {
            return None;
        };
        self.window_action_bar_layout(idx)?
            .buttons
            .into_iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(button, _)| button)
    }

    fn hit_picker_row(&self, x: i32, y: i32) -> Option<usize> {
        let layout = self.window_picker_layout()?;
        layout
            .rows
            .into_iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(filtered_pos, _)| filtered_pos)
    }

    fn hit_picker_action(&self, x: i32, y: i32) -> Option<WindowPickerAction> {
        let layout = self.window_picker_layout()?;
        if layout.close_rect.contains(x, y) {
            return Some(WindowPickerAction::Close);
        }
        layout
            .actions
            .into_iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(action, _)| action)
    }

    fn window_cursor_for(&self, x: i32, y: i32) -> CursorHint {
        if self.picker_open() {
            if self.hit_picker_action(x, y).is_some() || self.hit_picker_row(x, y).is_some() {
                return CursorHint::Pointer;
            }
            return CursorHint::Arrow;
        }
        if self.hit_window_action_bar(x, y).is_some() || self.hit_window_hud(x, y).is_some() {
            return CursorHint::Pointer;
        }
        if self.workspace_window_at(x, y).is_some() {
            CursorHint::Pointer
        } else {
            CursorHint::Crosshair
        }
    }

    fn is_window_double_click(&self, target_idx: usize, pos: (i32, i32), now_ms: u64) -> bool {
        let Some((prev_ms, prev_pos, prev_idx)) = self.last_window_click else {
            return false;
        };
        prev_idx == target_idx
            && now_ms.saturating_sub(prev_ms) <= WINDOW_DOUBLE_CLICK_MS
            && (pos.0 - prev_pos.0).abs() <= WINDOW_DOUBLE_CLICK_DIST
            && (pos.1 - prev_pos.1).abs() <= WINDOW_DOUBLE_CLICK_DIST
    }

    fn window_on_left_down(&mut self) -> EngineOutcome {
        let (x, y) = self.cursor;
        match self.window_sub_state {
            WindowSubState::Picker(_) => {
                if let Some(action) = self.hit_picker_action(x, y) {
                    self.window_press = Some(WindowPressTarget::PickerAction(action));
                } else if let Some(row) = self.hit_picker_row(x, y) {
                    self.window_press = Some(WindowPressTarget::PickerRow(row));
                } else if let Some(layout) = self.window_picker_layout() {
                    if !layout.panel.contains(x, y) {
                        self.window_press = Some(WindowPressTarget::PickerOutside);
                    } else {
                        self.window_press = None;
                    }
                }
                EngineOutcome::Redraw
            }
            WindowSubState::Locked(locked_idx) => {
                if let Some(button) = self.hit_window_action_bar(x, y) {
                    self.window_press = Some(WindowPressTarget::Bar(button));
                    return EngineOutcome::Redraw;
                }
                if let Some(button) = self.hit_window_hud(x, y) {
                    self.window_press = Some(WindowPressTarget::Hud(button));
                    return EngineOutcome::Redraw;
                }
                // 优先支持对已锁定窗口原地双击（即使该窗原本在重叠栈下层）。
                let now = self.now_ms();
                let locked_contains = self
                    .workspace_windows
                    .get(locked_idx)
                    .and_then(|w| w.rect)
                    .is_some_and(|rect| IntRect::from(rect).contains(x, y));
                if locked_contains && self.is_window_double_click(locked_idx, (x, y), now) {
                    self.window_press = Some(WindowPressTarget::Window(locked_idx));
                    return EngineOutcome::Redraw;
                }
                if let Some(idx) = self.workspace_window_at(x, y) {
                    self.window_press = Some(WindowPressTarget::Window(idx));
                } else {
                    // 点击空白处：在 LeftUp 时解除锁定回到 Hover。
                    self.window_press = None;
                    self.window_sub_state = WindowSubState::Hover;
                    self.last_window_click = None;
                    self.refresh_workspace_hover();
                }
                EngineOutcome::Redraw
            }
            WindowSubState::Hover => {
                if let Some(button) = self.hit_window_hud(x, y) {
                    self.window_press = Some(WindowPressTarget::Hud(button));
                    return EngineOutcome::Redraw;
                }
                // 若当前已通过滚轮/Tab 选中光标下某个重叠窗口，保留该选中窗而不跳回顶层。
                let target = self
                    .workspace_hovered
                    .filter(|&idx| {
                        self.workspace_windows
                            .get(idx)
                            .and_then(|w| w.rect)
                            .is_some_and(|rect| IntRect::from(rect).contains(x, y))
                    })
                    .or_else(|| self.workspace_window_at(x, y));
                self.workspace_hovered = target;
                self.window_press = target.map(WindowPressTarget::Window);
                EngineOutcome::Redraw
            }
        }
    }

    fn window_on_left_up(&mut self) -> EngineOutcome {
        let (x, y) = self.cursor;
        let Some(pressed) = self.window_press.take() else {
            return EngineOutcome::Redraw;
        };
        match pressed {
            WindowPressTarget::Hud(button) => {
                if self.hit_window_hud(x, y) != Some(button) {
                    return EngineOutcome::Redraw;
                }
                match button {
                    WindowHudButton::ShadowToggle => self.toggle_window_shadow(),
                    WindowHudButton::AllWindows => {
                        let ret = match self.window_sub_state {
                            WindowSubState::Locked(idx) => PickerReturn::Locked(idx),
                            _ => PickerReturn::Hover,
                        };
                        self.open_window_picker(ret);
                        EngineOutcome::Redraw
                    }
                    WindowHudButton::SwitchToRegion => self.switch_window_to_region(),
                    WindowHudButton::Cancel => EngineOutcome::Cancelled,
                }
            }
            WindowPressTarget::Bar(button) => {
                let WindowSubState::Locked(locked_idx) = self.window_sub_state else {
                    return EngineOutcome::Redraw;
                };
                if self.hit_window_action_bar(x, y) != Some(button) {
                    return EngineOutcome::Redraw;
                }
                match button {
                    WindowBarButton::Copy => self.finish_window_action(locked_idx, WindowExit::Copy),
                    WindowBarButton::Save => {
                        let exit = if self.modifiers.shift && self.flags.toolbar_quick_save {
                            WindowExit::QuickSave
                        } else {
                            WindowExit::Save
                        };
                        self.finish_window_action(locked_idx, exit)
                    }
                    WindowBarButton::QuickSave => {
                        if self.flags.toolbar_quick_save {
                            self.finish_window_action(locked_idx, WindowExit::QuickSave)
                        } else {
                            EngineOutcome::Redraw
                        }
                    }
                    WindowBarButton::Pin => self.finish_window_action(locked_idx, WindowExit::Pin),
                    WindowBarButton::Preview => {
                        self.finish_window_action(locked_idx, WindowExit::Preview)
                    }
                    WindowBarButton::Ocr => self.finish_window_action(locked_idx, WindowExit::Ocr),
                    WindowBarButton::Qr => self.finish_window_action(locked_idx, WindowExit::Qr),
                    WindowBarButton::ShadowToggle => self.toggle_window_shadow(),
                }
            }
            WindowPressTarget::PickerOutside => {
                if let Some(layout) = self.window_picker_layout() {
                    if !layout.panel.contains(x, y) {
                        self.close_window_picker();
                    }
                }
                EngineOutcome::Redraw
            }
            WindowPressTarget::PickerAction(action) => {
                if self.hit_picker_action(x, y) != Some(action) {
                    return EngineOutcome::Redraw;
                }
                match action {
                    WindowPickerAction::Close => {
                        self.close_window_picker();
                        EngineOutcome::Redraw
                    }
                    WindowPickerAction::ShadowToggle => self.toggle_window_shadow(),
                    WindowPickerAction::Copy => self
                        .picker_selected_window_index()
                        .map(|idx| self.finish_window_action(idx, WindowExit::Copy))
                        .unwrap_or(EngineOutcome::Redraw),
                    WindowPickerAction::Save => self
                        .picker_selected_window_index()
                        .map(|idx| self.finish_window_action(idx, WindowExit::Save))
                        .unwrap_or(EngineOutcome::Redraw),
                    WindowPickerAction::Pin => self
                        .picker_selected_window_index()
                        .map(|idx| self.finish_window_action(idx, WindowExit::Pin))
                        .unwrap_or(EngineOutcome::Redraw),
                    WindowPickerAction::Preview => self
                        .picker_selected_window_index()
                        .map(|idx| self.finish_window_action(idx, WindowExit::Preview))
                        .unwrap_or(EngineOutcome::Redraw),
                }
            }
            WindowPressTarget::PickerRow(filtered_pos) => {
                if self.hit_picker_row(x, y) != Some(filtered_pos) {
                    return EngineOutcome::Redraw;
                }
                let filtered = self.picker_filtered_indices();
                let Some(&win_idx) = filtered.get(filtered_pos) else {
                    return EngineOutcome::Redraw;
                };
                let is_on_screen = self
                    .workspace_windows
                    .get(win_idx)
                    .is_some_and(|w| w.rect.is_some());
                if is_on_screen {
                    // 同屏窗口：立即关闭抽屉并锁定该窗、弹出紧凑动作条。
                    self.window_sub_state = WindowSubState::Locked(win_idx);
                    self.workspace_hovered = Some(win_idx);
                    self.last_window_click = Some((self.now_ms(), (x, y), win_idx));
                    return EngineOutcome::Redraw;
                }
                // 跨屏窗口：单击选中并在底栏提供一键出口，双击直接抓取预览。
                let now = self.now_ms();
                if self.is_window_double_click(win_idx, (x, y), now) {
                    self.last_window_click = None;
                    return self.finish_window_action(win_idx, WindowExit::Preview);
                }
                if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
                    picker.selected = filtered_pos;
                }
                self.last_window_click = Some((now, (x, y), win_idx));
                EngineOutcome::Redraw
            }
            WindowPressTarget::Window(idx) => {
                let still_inside = self
                    .workspace_windows
                    .get(idx)
                    .and_then(|w| w.rect)
                    .is_some_and(|rect| IntRect::from(rect).contains(x, y));
                if !still_inside {
                    return EngineOutcome::Redraw;
                }
                let now = self.now_ms();
                match self.window_sub_state {
                    WindowSubState::Locked(locked_idx) if locked_idx == idx => {
                        if self.is_window_double_click(idx, (x, y), now) {
                            self.last_window_click = None;
                            return self.finish_window_action(idx, WindowExit::Preview);
                        }
                        self.last_window_click = Some((now, (x, y), idx));
                        EngineOutcome::Redraw
                    }
                    WindowSubState::Locked(_) | WindowSubState::Hover => {
                        self.window_sub_state = WindowSubState::Locked(idx);
                        self.workspace_hovered = Some(idx);
                        self.last_window_click = Some((now, (x, y), idx));
                        EngineOutcome::Redraw
                    }
                    WindowSubState::Picker(_) => EngineOutcome::Redraw,
                }
            }
        }
    }

    fn window_on_right_down(&mut self) -> EngineOutcome {
        let (x, y) = self.cursor;
        match self.window_sub_state {
            WindowSubState::Picker(_) => {
                self.close_window_picker();
                EngineOutcome::Redraw
            }
            WindowSubState::Locked(locked_idx) => {
                let locked_contains = self
                    .workspace_windows
                    .get(locked_idx)
                    .and_then(|w| w.rect)
                    .is_some_and(|rect| IntRect::from(rect).contains(x, y));
                let target = if locked_contains {
                    Some(locked_idx)
                } else {
                    self.workspace_window_at(x, y).or(Some(locked_idx))
                };
                match target {
                    Some(idx) => self.finish_window_action(idx, WindowExit::Copy),
                    None => EngineOutcome::Redraw,
                }
            }
            WindowSubState::Hover => {
                let target = self
                    .workspace_hovered
                    .filter(|&idx| {
                        self.workspace_windows
                            .get(idx)
                            .and_then(|w| w.rect)
                            .is_some_and(|rect| IntRect::from(rect).contains(x, y))
                    })
                    .or_else(|| self.workspace_window_at(x, y));
                match target {
                    Some(idx) => self.finish_window_action(idx, WindowExit::Copy),
                    None => EngineOutcome::Redraw,
                }
            }
        }
    }

    fn window_on_wheel(&mut self, delta: i32) -> EngineOutcome {
        if delta == 0 {
            return EngineOutcome::Redraw;
        }
        match &self.window_sub_state {
            WindowSubState::Hover => {
                self.cycle_workspace_hover(delta, false);
                EngineOutcome::Redraw
            }
            WindowSubState::Locked(_) => EngineOutcome::Redraw,
            WindowSubState::Picker(_) => {
                let Some(layout) = self.window_picker_layout() else {
                    return EngineOutcome::Redraw;
                };
                let total = self.picker_filtered_indices().len();
                let max_scroll = total.saturating_sub(layout.visible_rows.max(1));
                if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
                    if delta > 0 {
                        picker.scroll = picker.scroll.saturating_sub(1);
                    } else {
                        picker.scroll = (picker.scroll + 1).min(max_scroll);
                    }
                }
                EngineOutcome::Redraw
            }
        }
    }

    fn adjust_picker_scroll(&mut self) {
        let Some(layout) = self.window_picker_layout() else {
            return;
        };
        let visible = layout.visible_rows.max(1);
        let total = self.picker_filtered_indices().len();
        let max_scroll = total.saturating_sub(visible);
        if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
            if total == 0 {
                picker.selected = 0;
                picker.scroll = 0;
                return;
            }
            picker.selected = picker.selected.min(total - 1);
            if picker.selected < picker.scroll {
                picker.scroll = picker.selected;
            } else if picker.selected >= picker.scroll + visible {
                picker.scroll = picker.selected + 1 - visible;
            }
            picker.scroll = picker.scroll.min(max_scroll);
        }
    }

    fn window_on_key(&mut self, key: LogicalKey, shift: bool) -> EngineOutcome {
        // 速搜抽屉：焦点隔离，单字母键与 Space 不得误触发外部快捷键。
        if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
            if !picker.composition.is_empty() {
                if key == LogicalKey::Escape {
                    picker.composition.clear();
                }
                return EngineOutcome::Redraw;
            }
            match key {
                LogicalKey::Escape | LogicalKey::WindowPicker => {
                    self.close_window_picker();
                    return EngineOutcome::Redraw;
                }
                LogicalKey::ArrowUp => {
                    if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
                        picker.selected = picker.selected.saturating_sub(1);
                    }
                    self.adjust_picker_scroll();
                    return EngineOutcome::Redraw;
                }
                LogicalKey::ArrowDown => {
                    let total = self.picker_filtered_indices().len();
                    if total > 0 {
                        if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
                            picker.selected = (picker.selected + 1).min(total - 1);
                        }
                        self.adjust_picker_scroll();
                    }
                    return EngineOutcome::Redraw;
                }
                LogicalKey::Delete => {
                    if let WindowSubState::Picker(picker) = &mut self.window_sub_state {
                        picker.query.pop();
                        picker.selected = 0;
                        picker.scroll = 0;
                        picker.hovered_row = None;
                    }
                    return EngineOutcome::Redraw;
                }
                LogicalKey::Enter => {
                    return self
                        .picker_selected_window_index()
                        .map(|idx| self.finish_window_action(idx, WindowExit::Preview))
                        .unwrap_or(EngineOutcome::Redraw);
                }
                LogicalKey::CopyAction => {
                    return self
                        .picker_selected_window_index()
                        .map(|idx| self.finish_window_action(idx, WindowExit::Copy))
                        .unwrap_or(EngineOutcome::Redraw);
                }
                LogicalKey::SaveAction => {
                    if !self.flags.toolbar_save || (shift && !self.flags.toolbar_quick_save) {
                        return EngineOutcome::Redraw;
                    }
                    let exit = if shift {
                        WindowExit::QuickSave
                    } else {
                        WindowExit::Save
                    };
                    return self
                        .picker_selected_window_index()
                        .map(|idx| self.finish_window_action(idx, exit))
                        .unwrap_or(EngineOutcome::Redraw);
                }
                _ => return EngineOutcome::Redraw,
            }
        }

        match self.window_sub_state {
            WindowSubState::Locked(locked_idx) => match key {
                LogicalKey::Escape => {
                    self.window_sub_state = WindowSubState::Hover;
                    self.last_window_click = None;
                    self.refresh_workspace_hover();
                    EngineOutcome::Redraw
                }
                LogicalKey::Enter => self.finish_window_action(locked_idx, WindowExit::Preview),
                LogicalKey::CopyAction => self.finish_window_action(locked_idx, WindowExit::Copy),
                LogicalKey::SaveAction => {
                    if !self.flags.toolbar_save || (shift && !self.flags.toolbar_quick_save) {
                        EngineOutcome::Redraw
                    } else {
                        self.finish_window_action(
                            locked_idx,
                            if shift {
                                WindowExit::QuickSave
                            } else {
                                WindowExit::Save
                            },
                        )
                    }
                }
                LogicalKey::Mode(ToolMode::Pen) => {
                    self.finish_window_action(locked_idx, WindowExit::Pin)
                }
                LogicalKey::Tool(AnnotationTool::Spotlight) => self.toggle_window_shadow(),
                LogicalKey::WindowPicker => {
                    self.open_window_picker(PickerReturn::Locked(locked_idx));
                    EngineOutcome::Redraw
                }
                _ => EngineOutcome::Redraw,
            },
            WindowSubState::Hover => match key {
                LogicalKey::Escape => EngineOutcome::Cancelled,
                LogicalKey::Enter => self
                    .workspace_hovered
                    .map(|idx| self.finish_window_action(idx, WindowExit::Preview))
                    .unwrap_or(EngineOutcome::Redraw),
                LogicalKey::CopyAction => self
                    .workspace_hovered
                    .map(|idx| self.finish_window_action(idx, WindowExit::Copy))
                    .unwrap_or(EngineOutcome::Redraw),
                LogicalKey::SaveAction => {
                    if !self.flags.toolbar_save || (shift && !self.flags.toolbar_quick_save) {
                        EngineOutcome::Redraw
                    } else {
                        self.workspace_hovered
                            .map(|idx| {
                                self.finish_window_action(
                                    idx,
                                    if shift {
                                        WindowExit::QuickSave
                                    } else {
                                        WindowExit::Save
                                    },
                                )
                            })
                            .unwrap_or(EngineOutcome::Redraw)
                    }
                }
                LogicalKey::Mode(ToolMode::Pen) => self
                    .workspace_hovered
                    .map(|idx| self.finish_window_action(idx, WindowExit::Pin))
                    .unwrap_or(EngineOutcome::Redraw),
                LogicalKey::Tab => {
                    let delta = if shift { 1 } else { -1 };
                    self.cycle_workspace_hover(delta, true);
                    EngineOutcome::Redraw
                }
                LogicalKey::ArrowUp => {
                    self.cycle_workspace_hover(1, false);
                    EngineOutcome::Redraw
                }
                LogicalKey::ArrowDown => {
                    self.cycle_workspace_hover(-1, false);
                    EngineOutcome::Redraw
                }
                LogicalKey::Tool(AnnotationTool::Spotlight) => self.toggle_window_shadow(),
                LogicalKey::WindowPicker => {
                    self.open_window_picker(PickerReturn::Hover);
                    EngineOutcome::Redraw
                }
                LogicalKey::Space => self.switch_window_to_region(),
                _ => EngineOutcome::Redraw,
            },
            WindowSubState::Picker(_) => EngineOutcome::Redraw,
        }
    }

    fn drop_highlight_if_cursor_left(&mut self) {
        if self.state != EngineState::Idle {
            return;
        }
        let Some(rect) = self.snap_stack.frame_rect(self.snap_index) else {
            return;
        };
        if !IntRect::from(rect).contains(self.cursor.0, self.cursor.1) {
            self.snap_stack = SnapStack::empty();
            self.snap_index = 0;
        }
    }

    fn queue_snap_request(&mut self) {
        // 工作区模式下的窗口候选由壳直接下发,不再向平台吸附 provider 查询。
        if !self.snap_enabled
            || self.state != EngineState::Idle
            || !self.workspace_mode.is_region()
        {
            return;
        }
        if self.snap_cursor == Some(self.cursor) {
            return;
        }
        self.snap_generation = self.snap_generation.saturating_add(1);
        self.pending_snap = Some(SnapRequest {
            generation: self.snap_generation,
            cursor: self.cursor,
        });
        self.snap_cursor = Some(self.cursor);
    }

    /// R7:滚轮在命中栈父子层级间切换高亮(端点钳制)。仅悬停态消费。
    /// 菜单或「更多」打开时改为滚动列表,不改选区。
    fn on_wheel(&mut self, delta: i32) -> EngineOutcome {
        if delta != 0 && (self.more_open || self.state == EngineState::Menu) {
            let step = self.metrics().menu_item_h;
            let next = self.menu_scroll - delta.signum() * step;
            self.menu_scroll = next.max(0);
            return EngineOutcome::Redraw;
        }
        if self.workspace_mode == WorkspaceMode::Window {
            return self.window_on_wheel(delta);
        }
        if delta == 0 || self.state != EngineState::Idle || self.snap_stack.is_empty() {
            return EngineOutcome::Redraw;
        }
        let step = if delta > 0 {
            SnapStep::Parent
        } else {
            SnapStep::Child
        };
        self.snap_index = self.snap_stack.step(self.snap_index, step);
        EngineOutcome::Redraw
    }

    /// R7:命中栈指示的当前高亮区域(不要求悬停态)。
    fn highlighted_snap(&self) -> Option<PhysicalRect> {
        if !self.snap_enabled {
            return None;
        }
        self.snap_stack.frame_rect(self.snap_index)
    }

    /// R7:清空命中栈与高亮(进入拖动/选区/终态时调用)。
    /// 选区确认时一并丢掉尚未写入的保留结果。
    fn clear_snap(&mut self) {
        self.snap_stack = SnapStack::empty();
        self.snap_index = 0;
        self.snap_click = None;
        self.held_snap = None;
        self.snap_gesture_moved = false;
    }

    fn clamp_point(&self, x: i32, y: i32) -> (i32, i32) {
        (
            x.clamp(0, self.width as i32 - 1),
            y.clamp(0, self.height as i32 - 1),
        )
    }

    fn adopt_cursor(&mut self, x: i32, y: i32) {
        let next = self.clamp_point(x, y);
        if next != self.cursor && self.state != EngineState::Idle {
            self.snap_gesture_moved = true;
        }
        self.cursor = next;
        self.cursor_valid = true;
    }

    /// 点击没有形成选区:光标没离开过请求点则写入保留结果;离开过则重新入队。
    fn finish_unselected_hover(&mut self) {
        if !self.snap_enabled {
            return;
        }
        self.drop_highlight_if_cursor_left();
        if self.snap_gesture_moved || self.snap_cursor != Some(self.cursor) {
            self.held_snap = None;
            self.snap_gesture_moved = false;
            self.snap_cursor = None;
            self.queue_snap_request();
            return;
        }
        if let Some(held) = self.held_snap.take() {
            if held.generation == self.snap_generation && held.cursor == self.cursor {
                self.commit_snap_stack(held.stack);
            }
        }
    }

    fn update_drag(&mut self) {
        match self.state {
            EngineState::Dragging { anchor_x, anchor_y } => {
                // R7:按下后任一分量位移越过点击抖动阈值才放弃"点击确认
                // 高亮",改为自由拖选;阈值内手抖仍按点击处理(与 Web
                // 覆盖层同阈值),越过阈值后不回退(拖动途中回到阈值内
                // 也不恢复吸附)。
                if self.snap_click.is_some()
                    && ((self.cursor.0 - anchor_x).abs() > SNAP_DRAG_THRESHOLD
                        || (self.cursor.1 - anchor_y).abs() > SNAP_DRAG_THRESHOLD)
                {
                    self.snap_click = None;
                }
                self.assign_selection(Self::drag_rect_constrained(
                    (anchor_x, anchor_y),
                    self.cursor,
                    (self.width as i32, self.height as i32),
                    self.modifiers.shift,
                    self.modifiers.alt,
                ));
            }
            EngineState::Adjusting { handle } => {
                let screen = (self.width as i32, self.height as i32);
                if self.modifiers.shift && Self::is_corner_handle(handle) {
                    if let Some(origin) = self.adjust_origin.or(self.selection) {
                        self.assign_selection(Self::resize_by_corner_locked(
                            origin,
                            handle,
                            self.cursor,
                            screen,
                        ));
                    }
                } else if let Some(selection) = self.selection {
                    self.assign_selection(Self::resize_by_handle(
                        selection,
                        handle,
                        self.cursor,
                        screen,
                    ));
                }
            }
            EngineState::AdjustingEdge { edge } => {
                if let Some(selection) = self.selection {
                    self.assign_selection(Self::resize_by_edge(
                        selection,
                        edge,
                        self.cursor,
                        (self.width as i32, self.height as i32),
                    ));
                }
            }
            EngineState::Moving {
                origin,
                grab_x,
                grab_y,
            } => {
                self.assign_selection(Self::translate(
                    origin,
                    self.cursor.0 - grab_x,
                    self.cursor.1 - grab_y,
                    (self.width as i32, self.height as i32),
                ));
            }
            EngineState::Drawing { anchor_x, anchor_y } => {
                let point = self.clamp_to_selection(self.cursor);
                self.update_draft((anchor_x, anchor_y), point);
            }
            _ => {}
        }
    }

    fn on_left_down(&mut self) -> EngineOutcome {
        let (x, y) = self.cursor;
        // 文本编辑中点击:先提交当前文本,再按本次点击继续。
        if self.text_edit.is_some() {
            self.commit_text_edit();
        }
        if self.workspace_mode == WorkspaceMode::Window {
            return self.window_on_left_down();
        }
        // R7: 标尺/取色态下仍优先放行悬浮工具栏与「更多」/右键菜单点击，允许通过界面按钮切换开关或结束选区。
        if self.eyedropper_active || self.ruler_active {
            if self.state == EngineState::Menu {
                if let Some(action) = self.hit_menu(x, y) {
                    self.state = EngineState::PressingChrome { action };
                    return EngineOutcome::Redraw;
                }
            } else if self.state == EngineState::Selected {
                if let Some(action) = self.hit_more_panel(x, y) {
                    self.state = EngineState::PressingChrome { action };
                    return EngineOutcome::Redraw;
                }
                if let Some(action) = self.hit_toolbar(x, y) {
                    self.state = EngineState::PressingChrome { action };
                    return EngineOutcome::Redraw;
                }
            }
        }
        if self.eyedropper_active {
            return EngineOutcome::Action(SelectionAction::CopyColor);
        }
        if self.ruler_active {
            self.ruler_line = Some(((x, y), (x, y)));
            self.ruler_dragging = true;
            return EngineOutcome::Redraw;
        }
        match self.state {
            EngineState::Idle => {
                if self.workspace_fixed {
                    return EngineOutcome::Redraw;
                }
                // R7:点击确认当前高亮区域——按下时记住高亮,松开前未拖动则
                // 采纳为选区;发生拖动则走自由框选。
                self.snap_click = self.highlighted_snap();
                self.state = EngineState::Dragging {
                    anchor_x: x,
                    anchor_y: y,
                };
                self.selection = None;
                self.last_region_click = None;
                self.clear_annotations();
                EngineOutcome::Redraw
            }
            EngineState::Dragging { .. } => EngineOutcome::Redraw,
            EngineState::Selected => {
                // 「更多」面板绘制在横条之上(顶边重叠时面板可见),
                // 命中顺序必须与绘制顺序一致:先面板,再样式条,后横条。
                if let Some(action) = self.hit_more_panel(x, y) {
                    self.state = EngineState::PressingChrome { action };
                    return EngineOutcome::Redraw;
                }
                if let Some(chip) = self.hit_style(x, y) {
                    self.apply_style(chip);
                    return EngineOutcome::Redraw;
                }
                if let Some(action) = self.hit_toolbar(x, y) {
                    self.state = EngineState::PressingChrome { action };
                    return EngineOutcome::Redraw;
                }
                if self.workspace_fixed {
                    // 整帧工作区:选区不可移动/缩放,也不重开拖选;仅即时标注
                    // 工具可在帧内落笔(与 Web 工作区行为一致)。
                    if self.tool.is_some() && self.selection.is_some() {
                        self.begin_annotation_draw();
                    }
                    return EngineOutcome::Redraw;
                }
                if let Some(selection) = self.selection {
                    let interior = IntRect::from(selection).contains(x, y);
                    if self.tool.is_some() && interior {
                        self.begin_annotation_draw();
                        return EngineOutcome::Redraw;
                    }
                    if let Some(handle) = composer::handle_hit(self.metrics(), selection, x, y) {
                        self.adjust_origin = Some(selection);
                        self.state = EngineState::Adjusting { handle };
                        return EngineOutcome::Redraw;
                    }
                    if let Some(edge) = composer::edge_hit(self.metrics(), selection, x, y) {
                        self.state = EngineState::AdjustingEdge { edge };
                        return EngineOutcome::Redraw;
                    }
                    let sel = IntRect::from(selection);
                    if sel.contains(x, y) {
                        self.state = EngineState::Moving {
                            origin: selection,
                            grab_x: x,
                            grab_y: y,
                        };
                        return EngineOutcome::Redraw;
                    }
                }
                // 选区外:清标注并重新拖出新选区(新选区从零开始标注)。
                self.snap_click = None;
                self.state = EngineState::Dragging {
                    anchor_x: x,
                    anchor_y: y,
                };
                self.selection = None;
                self.last_region_click = None;
                self.clear_annotations();
                EngineOutcome::Redraw
            }
            EngineState::Adjusting { .. }
            | EngineState::AdjustingEdge { .. }
            | EngineState::Moving { .. }
            | EngineState::PressingChrome { .. }
            | EngineState::Drawing { .. } => EngineOutcome::Redraw,
            EngineState::Menu => {
                if let Some(action) = self.hit_menu(x, y) {
                    self.state = EngineState::PressingChrome { action };
                    return EngineOutcome::Redraw;
                }
                // 菜单外点击关闭菜单,保留选区。
                self.state = if self.selection.is_some() {
                    EngineState::Selected
                } else {
                    EngineState::Idle
                };
                EngineOutcome::Redraw
            }
        }
    }

    fn on_left_up(&mut self) -> EngineOutcome {
        if self.workspace_mode == WorkspaceMode::Window {
            return self.window_on_left_up();
        }
        if !matches!(self.state, EngineState::PressingChrome { .. }) {
            if self.eyedropper_active {
                return EngineOutcome::Redraw;
            }
            if self.ruler_active && self.ruler_dragging {
                self.ruler_dragging = false;
                if let Some((start, end)) = self.ruler_line {
                    let dist = (end.0 - start.0).abs().max((end.1 - start.1).abs());
                    if dist < 3 {
                        // 单击未拉线：回到自动边缘测距并复制当前尺寸读数。
                        self.ruler_line = None;
                        return EngineOutcome::Action(SelectionAction::CopyColor);
                    }
                }
                return EngineOutcome::Redraw;
            }
        }
        match self.state {
            EngineState::Dragging { anchor_x, anchor_y } => {
                // R7:未拖动的点击采纳悬停高亮区域(点击确认);高亮太小时按
                // 原"太小"路径处理(不产生选区)。
                if let Some(rect) = self.snap_click.take() {
                    if rect.width >= MIN_SELECTION_SIZE && rect.height >= MIN_SELECTION_SIZE {
                        self.assign_selection(rect);
                        self.state = if self.selection.is_some() {
                            EngineState::Selected
                        } else {
                            EngineState::Idle
                        };
                        self.clear_snap();
                        return EngineOutcome::Redraw;
                    }
                }
                let rect = Self::drag_rect_constrained(
                    (anchor_x, anchor_y),
                    self.cursor,
                    (self.width as i32, self.height as i32),
                    self.modifiers.shift,
                    self.modifiers.alt,
                );
                if rect.width >= MIN_SELECTION_SIZE && rect.height >= MIN_SELECTION_SIZE {
                    self.assign_selection(rect);
                    self.state = if self.selection.is_some() {
                        EngineState::Selected
                    } else {
                        EngineState::Idle
                    };
                    self.clear_snap();
                } else {
                    self.selection = None;
                    self.state = EngineState::Idle;
                    self.finish_unselected_hover();
                }
                EngineOutcome::Redraw
            }
            EngineState::Adjusting { .. } | EngineState::AdjustingEdge { .. } => {
                self.adjust_origin = None;
                self.last_region_click = None;
                self.state = EngineState::Selected;
                EngineOutcome::Redraw
            }
            EngineState::Moving {
                origin,
                grab_x,
                grab_y,
            } => {
                self.state = EngineState::Selected;
                let stationary = self.selection == Some(origin)
                    && (self.cursor.0 - grab_x).abs() <= WINDOW_DOUBLE_CLICK_DIST
                    && (self.cursor.1 - grab_y).abs() <= WINDOW_DOUBLE_CLICK_DIST;
                if stationary && self.tool.is_none() && self.flags.toolbar_copy {
                    let now = self.now_ms();
                    let is_double = self.last_region_click.is_some_and(|(prev_ms, prev_pos)| {
                        now.saturating_sub(prev_ms) <= WINDOW_DOUBLE_CLICK_MS
                            && (self.cursor.0 - prev_pos.0).abs() <= WINDOW_DOUBLE_CLICK_DIST
                            && (self.cursor.1 - prev_pos.1).abs() <= WINDOW_DOUBLE_CLICK_DIST
                    });
                    if is_double {
                        self.last_region_click = None;
                        return EngineOutcome::Action(SelectionAction::Copy);
                    }
                    self.last_region_click = Some((now, self.cursor));
                } else {
                    self.last_region_click = None;
                }
                EngineOutcome::Redraw
            }
            EngineState::Drawing { .. } => {
                self.commit_draft();
                self.state = EngineState::Selected;
                EngineOutcome::Redraw
            }
            EngineState::PressingChrome { action } => {
                let (x, y) = self.cursor;
                // 横条内部动作(工具切换/撤销/重做/删除/更多)与「标注」入口
                // (仅即时标注开启时)由引擎就地消费,不向会话层产出 Action;
                // 关闭即时标注时「标注」仍按既有路径交回会话层打开预览编辑器。
                if self.is_internal_annotation_action(action) {
                    let still = self.hit_toolbar(x, y) == Some(action)
                        || self.hit_more_panel(x, y) == Some(action)
                        || self.hit_menu(x, y) == Some(action);
                    self.state = if self.selection.is_some() {
                        EngineState::Selected
                    } else {
                        EngineState::Idle
                    };
                    if still {
                        self.apply_annotation_action(action);
                    }
                    return EngineOutcome::Redraw;
                }
                let still = self.hit_toolbar(x, y) == Some(action)
                    || self.hit_more_panel(x, y) == Some(action)
                    || self.hit_menu(x, y) == Some(action);
                self.state = if self.selection.is_some() {
                    EngineState::Selected
                } else {
                    EngineState::Idle
                };
                if still {
                    if action == SelectionAction::Cancel {
                        EngineOutcome::Cancelled
                    } else if let Some(outcome) = self.recording_confirm_outcome(action) {
                        outcome
                    } else if action == SelectionAction::Save
                        && self.modifiers.shift
                        && self.flags.toolbar_quick_save
                    {
                        EngineOutcome::Action(SelectionAction::QuickSave)
                    } else {
                        EngineOutcome::Action(action)
                    }
                } else {
                    EngineOutcome::Redraw
                }
            }
            _ => EngineOutcome::Redraw,
        }
    }

    fn on_right_down(&mut self) -> EngineOutcome {
        if self.workspace_mode == WorkspaceMode::Window {
            return self.window_on_right_down();
        }
        match self.state {
            EngineState::Idle => EngineOutcome::Action(SelectionAction::Cancel),
            EngineState::Selected => {
                self.menu_anchor = self.cursor;
                self.menu_scroll = 0;
                self.state = EngineState::Menu;
                EngineOutcome::Redraw
            }
            EngineState::Menu => {
                // 右键再次点击关闭菜单;取消语义只属于 Esc/菜单项或未框选态右键。
                self.state = EngineState::Selected;
                EngineOutcome::Redraw
            }
            _ => EngineOutcome::Redraw,
        }
    }

    fn on_key(&mut self, key: LogicalKey, shift: bool) -> EngineOutcome {
        // 文本编辑中:Esc 退出编辑、Enter 提交、Shift+Enter 换行、左右/Home/End 移光标、
        // 退格/删除删光标前字符;其余键不改变选择交互,也不终止会话(编辑优先于整体快捷键)。
        if let Some(edit) = self.text_edit.as_mut() {
            // 组合期间的确认、退格都由输入法处理，等待下一次组合更新或上屏。
            if !edit.preedit.is_empty() {
                if key == LogicalKey::Escape {
                    edit.preedit.clear();
                }
                return EngineOutcome::Redraw;
            }
            match key {
                LogicalKey::Escape => {
                    // Esc 放弃编辑会话:不写回文本,也必须同时丢弃气泡回写
                    // 目标,否则残留索引会把后续文字编辑错误写回旧图元。
                    self.text_edit = None;
                    self.bubble_edit = None;
                    return EngineOutcome::Redraw;
                }
                LogicalKey::Enter => {
                    if shift {
                        edit.insert("\n");
                    } else {
                        self.commit_text_edit();
                    }
                    return EngineOutcome::Redraw;
                }
                LogicalKey::Delete => {
                    edit.backspace();
                    return EngineOutcome::Redraw;
                }
                LogicalKey::ArrowLeft => {
                    edit.move_left();
                    return EngineOutcome::Redraw;
                }
                LogicalKey::ArrowRight => {
                    edit.move_right();
                    return EngineOutcome::Redraw;
                }
                LogicalKey::Home => {
                    edit.move_home();
                    return EngineOutcome::Redraw;
                }
                LogicalKey::End => {
                    edit.move_end();
                    return EngineOutcome::Redraw;
                }
                _ => return EngineOutcome::Redraw,
            }
        }
        if self.workspace_mode == WorkspaceMode::Window {
            return self.window_on_key(key, shift);
        }
        match key {
            LogicalKey::Space => {
                if self.workspace_mode == WorkspaceMode::Region
                    && self.state == EngineState::Idle
                    && self.selection.is_none()
                    && self.text_edit.is_none()
                    && self.can_switch_workspace_mode()
                {
                    return self.switch_region_to_window();
                }
                EngineOutcome::Redraw
            }
            LogicalKey::CopyAction => {
                if self.state == EngineState::Selected
                    && self.selection.is_some()
                    && self.flags.toolbar_copy
                {
                    EngineOutcome::Action(SelectionAction::Copy)
                } else {
                    EngineOutcome::Redraw
                }
            }
            LogicalKey::SaveAction => {
                if self.state == EngineState::Selected
                    && self.selection.is_some()
                    && self.flags.toolbar_save
                {
                    if shift {
                        if self.flags.toolbar_quick_save {
                            EngineOutcome::Action(SelectionAction::QuickSave)
                        } else {
                            EngineOutcome::Redraw
                        }
                    } else {
                        EngineOutcome::Action(SelectionAction::Save)
                    }
                } else {
                    EngineOutcome::Redraw
                }
            }
            LogicalKey::CycleColorFormat => {
                if self.flags.color_format_entry && self.magnifier_visible() {
                    self.color_format = self.color_format.next();
                }
                EngineOutcome::Redraw
            }
            LogicalKey::Tab => {
                if self.state == EngineState::Idle
                    && self.selection.is_none()
                    && self.flags.color_format_entry
                    && self.magnifier_visible()
                {
                    self.color_format = self.color_format.next();
                }
                EngineOutcome::Redraw
            }
            LogicalKey::WindowPicker
            | LogicalKey::Home
            | LogicalKey::End
            | LogicalKey::PasteAction => EngineOutcome::Redraw,
            LogicalKey::ToggleRuler => {
                if self.flags.ruler_entry {
                    self.ruler_active = !self.ruler_active;
                    if self.ruler_active {
                        self.eyedropper_active = false;
                        self.more_open = false;
                    } else {
                        self.ruler_line = None;
                        self.ruler_dragging = false;
                    }
                }
                EngineOutcome::Redraw
            }
            LogicalKey::ToggleEyedropper => {
                if self.flags.magnifier && self.flags.eyedropper_entry {
                    self.eyedropper_active = !self.eyedropper_active;
                    if self.eyedropper_active {
                        self.ruler_active = false;
                        self.ruler_line = None;
                        self.ruler_dragging = false;
                        self.more_open = false;
                    }
                }
                EngineOutcome::Redraw
            }
            LogicalKey::HistoryPrev => {
                if self.flags.selection_history_entry {
                    self.step_selection_history(false);
                }
                EngineOutcome::Redraw
            }
            LogicalKey::HistoryNext => {
                if self.flags.selection_history_entry {
                    self.step_selection_history(true);
                }
                EngineOutcome::Redraw
            }
            // Esc 分层(各层均保留选区与标注):文字编辑 → 独立取色/像素标尺 → 右键菜单 →
            // 「更多」面板 → 工具选中 → 取消截图。
            LogicalKey::Escape => {
                if self.eyedropper_active {
                    if self.flags.start_eyedropper {
                        EngineOutcome::Action(SelectionAction::Cancel)
                    } else {
                        self.eyedropper_active = false;
                        EngineOutcome::Redraw
                    }
                } else if self.ruler_active {
                    self.ruler_active = false;
                    self.ruler_line = None;
                    self.ruler_dragging = false;
                    EngineOutcome::Redraw
                } else if self.state == EngineState::Menu {
                    self.state = if self.selection.is_some() {
                        EngineState::Selected
                    } else {
                        EngineState::Idle
                    };
                    EngineOutcome::Redraw
                } else if self.more_open {
                    self.more_open = false;
                    EngineOutcome::Redraw
                } else if self.tool.is_some() {
                    self.tool = None;
                    EngineOutcome::Redraw
                } else {
                    EngineOutcome::Cancelled
                }
            }
            LogicalKey::Enter => {
                if self.ruler_active {
                    return EngineOutcome::Action(SelectionAction::CopyColor);
                }
                if self.flags.recording_entry && self.flags.record_format.is_some() {
                    if self.selection.is_none() {
                        return EngineOutcome::Redraw;
                    }
                    let before = self.selection;
                    return match self.gate_recording_rect() {
                        Ok(rect) => self.confirm_yielded_recording(
                            before,
                            rect,
                            EngineOutcome::Confirmed(rect),
                        ),
                        Err(message) => self.hold_rejected_recording(message),
                    };
                }
                match self.selection {
                    Some(rect) => EngineOutcome::Confirmed(rect),
                    None => EngineOutcome::Redraw,
                }
            }
            LogicalKey::Tool(tool) => {
                // 工具快捷键:选中态按下即选中该工具(再按取消选中);其余状态
                // (Idle/拖动中/无选区)与关闭即时标注时忽略。
                if self.state == EngineState::Selected && self.selection.is_some() {
                    self.select_tool(tool);
                }
                EngineOutcome::Redraw
            }
            LogicalKey::Mode(mode) => {
                // 模式快捷键(L/P/B):选中所属保留工具并切换到等效模式;
                // 关闭(或所属工具被开关关闭)时忽略。
                if self.state == EngineState::Selected && self.selection.is_some() {
                    self.select_mode(mode);
                }
                EngineOutcome::Redraw
            }
            LogicalKey::Undo => {
                self.undo_annotation();
                EngineOutcome::Redraw
            }
            LogicalKey::Redo => {
                self.redo_annotation();
                EngineOutcome::Redraw
            }
            LogicalKey::Delete => {
                self.delete_annotation();
                EngineOutcome::Redraw
            }
            LogicalKey::CopyColor => {
                if self.ruler_active || self.eyedropper_active {
                    EngineOutcome::Action(SelectionAction::CopyColor)
                } else if self.state == EngineState::Selected && self.selection.is_some() {
                    self.select_tool(AnnotationTool::Bubble);
                    EngineOutcome::Redraw
                } else if self.magnifier_visible() {
                    EngineOutcome::Action(SelectionAction::CopyColor)
                } else {
                    EngineOutcome::Redraw
                }
            }
            key @ (LogicalKey::ArrowLeft
            | LogicalKey::ArrowRight
            | LogicalKey::ArrowUp
            | LogicalKey::ArrowDown) => {
                if self.workspace_fixed
                    || self.state != EngineState::Selected
                    || self.selection.is_none()
                {
                    return EngineOutcome::Redraw;
                }
                let step = if shift { KEY_STEP_LARGE } else { KEY_STEP };
                let (dx, dy) = match key {
                    LogicalKey::ArrowLeft => (-step, 0),
                    LogicalKey::ArrowRight => (step, 0),
                    LogicalKey::ArrowUp => (0, -step),
                    LogicalKey::ArrowDown => (0, step),
                    _ => (0, 0),
                };
                if self.modifiers.ctrl {
                    self.resize_by_step(dx, dy);
                } else if self.modifiers.alt {
                    self.resize_top_left_by_step(dx, dy);
                } else {
                    self.nudge(dx, dy);
                }
                EngineOutcome::Redraw
            }
        }
    }

    /// 键盘整体移动选区,钳制在屏幕内。
    fn nudge(&mut self, dx: i32, dy: i32) {
        if let Some(selection) = self.selection {
            self.assign_selection(Self::translate(
                selection,
                dx,
                dy,
                (self.width as i32, self.height as i32),
            ));
        }
    }

    /// R3: 按 `,` / `.` 在近期选区历史队列（最多 12 条）中前后切换并钳制至当前帧内。
    fn step_selection_history(&mut self, forward: bool) {
        if self.workspace_fixed
            || !matches!(self.state, EngineState::Idle | EngineState::Selected)
            || self.selection_history.is_empty()
        {
            return;
        }
        let len = self.selection_history.len();
        let next_idx = match (self.history_cursor, forward) {
            (None, false) => len - 1,
            (None, true) => 0,
            (Some(idx), false) => idx.saturating_sub(1),
            (Some(idx), true) => (idx + 1).min(len - 1),
        };
        self.history_cursor = Some(next_idx);
        let raw = self.selection_history[next_idx];
        let clamped = self.clamp_history_rect(raw);
        self.clear_snap();
        self.clear_annotations();
        self.tool = None;
        self.more_open = false;
        self.assign_selection(clamped);
        if self.selection.is_some() {
            self.state = EngineState::Selected;
        }
    }

    fn clamp_history_rect(&self, rect: PhysicalRect) -> PhysicalRect {
        let w = rect.width.clamp(MIN_SELECTION_SIZE, self.width.max(MIN_SELECTION_SIZE));
        let h = rect.height.clamp(MIN_SELECTION_SIZE, self.height.max(MIN_SELECTION_SIZE));
        let x = rect.x.min(self.width.saturating_sub(w));
        let y = rect.y.min(self.height.saturating_sub(h));
        PhysicalRect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    /// Ctrl + 方向键步进微调选区右/下边界尺寸，钳制在屏幕内且不小于最小选区尺寸。
    fn resize_by_step(&mut self, dw: i32, dh: i32) {
        if let Some(selection) = self.selection {
            let max_w = self.width.saturating_sub(selection.x).max(MIN_SELECTION_SIZE);
            let max_h = self.height.saturating_sub(selection.y).max(MIN_SELECTION_SIZE);
            let next_w = (selection.width as i32 + dw)
                .clamp(MIN_SELECTION_SIZE as i32, max_w as i32) as u32;
            let next_h = (selection.height as i32 + dh)
                .clamp(MIN_SELECTION_SIZE as i32, max_h as i32) as u32;
            self.assign_selection(PhysicalRect {
                x: selection.x,
                y: selection.y,
                width: next_w,
                height: next_h,
            });
        }
    }

    /// R7: Alt + 方向键步进微调选区上/左边界（保持右/下边界不动），钳制在屏幕内且不小于最小选区尺寸。
    fn resize_top_left_by_step(&mut self, dx: i32, dy: i32) {
        if let Some(selection) = self.selection {
            let right = selection.x.saturating_add(selection.width);
            let bottom = selection.y.saturating_add(selection.height);
            let max_x = right.saturating_sub(MIN_SELECTION_SIZE) as i32;
            let max_y = bottom.saturating_sub(MIN_SELECTION_SIZE) as i32;
            let next_x = (selection.x as i32 + dx).clamp(0, max_x) as u32;
            let next_y = (selection.y as i32 + dy).clamp(0, max_y) as u32;
            let next_w = right.saturating_sub(next_x).max(MIN_SELECTION_SIZE);
            let next_h = bottom.saturating_sub(next_y).max(MIN_SELECTION_SIZE);
            self.assign_selection(PhysicalRect {
                x: next_x,
                y: next_y,
                width: next_w,
                height: next_h,
            });
        }
    }

    fn hit_toolbar(&self, x: i32, y: i32) -> Option<SelectionAction> {
        // 横条不可见时其几何不再可命中(不允许隐形按钮)。
        if !self.toolbar_visible() {
            return None;
        }
        self.unified_toolbar()?
            .buttons
            .into_iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(action, _)| action)
    }

    fn current_menu_items(&self) -> Vec<SelectionAction> {
        composer::current_menu_items(
            self.metrics(),
            self.selection,
            self.size(),
            self.flags,
            self.options.text_input,
        )
    }

    pub(crate) fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    fn hit_menu(&self, x: i32, y: i32) -> Option<SelectionAction> {
        let items = self.current_menu_items();
        let panel = composer::menu_panel(self.metrics(), self.menu_anchor, self.size(), &items);
        let separate = items.last() == Some(&SelectionAction::Cancel);
        composer::scrolled_action_rects(self.metrics(), panel, &items, self.menu_scroll, separate)
            .into_iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(action, _)| action)
    }

    // ---- 选区即时标注:工具/草稿/文本编辑与撤销栈。----

    /// 统一横条布局(面板 + 逐按钮矩形);无选区或主行为空时为 None。
    pub fn unified_toolbar(&self) -> Option<composer::UnifiedToolbar> {
        let selection = self.selection?;
        composer::unified_toolbar(
            self.metrics(),
            selection,
            self.size(),
            self.flags,
            self.options.text_input,
        )
    }

    /// 「更多」面板布局(面板 + 逐动作矩形);未展开或面板为空时为 None。
    pub(crate) fn more_panel(
        &self,
    ) -> Option<(composer::IntRect, Vec<(SelectionAction, composer::IntRect)>)> {
        if !self.more_open {
            return None;
        }
        let toolbar = self.unified_toolbar()?;
        let items = toolbar.menu.clone();
        if items.is_empty() {
            return None;
        }
        let (_, more_rect) = *toolbar
            .buttons
            .iter()
            .rev()
            .find(|(action, _)| *action == SelectionAction::More)?;
        let panel = composer::more_panel(
            self.metrics(),
            self.selection,
            more_rect,
            Some(toolbar.panel),
            self.size(),
            &items,
        );
        Some((
            panel,
            composer::scrolled_action_rects(self.metrics(), panel, &items, self.menu_scroll, false),
        ))
    }

    fn hit_more_panel(&self, x: i32, y: i32) -> Option<SelectionAction> {
        self.more_panel()?
            .1
            .into_iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(action, _)| action)
    }

    /// 点钳制到选区内部(标注绘制只发生在选区内)。
    fn clamp_to_selection(&self, point: (i32, i32)) -> (i32, i32) {
        match self.selection {
            Some(selection) => (
                point.0.clamp(
                    selection.x as i32,
                    selection.x as i32 + selection.width as i32 - 1,
                ),
                point.1.clamp(
                    selection.y as i32,
                    selection.y as i32 + selection.height as i32 - 1,
                ),
            ),
            None => point,
        }
    }

    /// 按下左键开始一次标注:序号/贴纸即落点、文字进入编辑、其余工具起草稿。
    fn begin_annotation_draw(&mut self) {
        let Some(tool) = self.tool else {
            return;
        };
        let point = self.clamp_to_selection(self.cursor);
        match tool {
            AnnotationTool::Number => {
                let value = self.next_number_value();
                let op = Annotation::Number {
                    x: point.0 as f64,
                    y: point.1 as f64,
                    value,
                    size: self.resolved_text_size() as f64,
                    color: self.options.color.clone(),
                };
                self.push_annotation(op);
            }
            AnnotationTool::Text => self.begin_text_edit(point.0, point.1),
            AnnotationTool::Sticker => self.place_sticker(point),
            _ => {
                self.state = EngineState::Drawing {
                    anchor_x: point.0,
                    anchor_y: point.1,
                };
                let op = self.draft_for(point, point);
                self.draft = Some(op);
            }
        }
    }

    /// 贴纸落点:默认素材按默认尺寸(96 逻辑像素 × scale)居中放在点击处,
    /// 钳制在选区内。原生壳无素材选择面板,素材选择在预览编辑器完成。
    fn place_sticker(&mut self, point: (i32, i32)) {
        let Some(selection) = self.selection else {
            return;
        };
        let id = if self.sticker_id.is_empty() {
            let Some((fallback, _)) = cropmark_imaging::annotate::stickers::STICKERS.first().copied() else {
                return;
            };
            fallback.to_string()
        } else {
            self.sticker_id.clone()
        };
        let size = (96.0 * f64::from(self.scale.max(1.0))).round() as i32;
        let x = point
            .0
            .clamp(
                selection.x as i32,
                (selection.x + selection.width) as i32 - size,
            )
            .max(selection.x as i32);
        let y = point
            .1
            .clamp(
                selection.y as i32,
                (selection.y + selection.height) as i32 - size,
            )
            .max(selection.y as i32);
        self.push_annotation(Annotation::Sticker {
            x: x as f64,
            y: y as f64,
            width: size as f64,
            height: size as f64,
            sticker: id,
        });
    }

    /// 按当前工具、模式与选项生成 (anchor → cursor) 草稿图元;与预览
    /// `draft()`/`freehandDraft()` 同规则(合并工具按模式落既有图元)。
    fn draft_for(&self, anchor: (i32, i32), cursor: (i32, i32)) -> Annotation {
        let tool = self.tool.unwrap_or(AnnotationTool::Rect);
        let mode = self.modes.mode_for(tool);
        let color = self.options.color.clone();
        let stroke_width = self.options.stroke_width;
        if tool.is_freehand() {
            let points = vec![
                Point {
                    x: anchor.0 as f64,
                    y: anchor.1 as f64,
                },
                Point {
                    x: cursor.0 as f64,
                    y: cursor.1 as f64,
                },
            ];
            return if mode == Some(ToolMode::Pen) {
                Annotation::Pen {
                    points,
                    color,
                    stroke_width,
                }
            } else {
                Annotation::Highlighter {
                    points,
                    color,
                    stroke_width,
                }
            };
        }
        if tool == AnnotationTool::Arrow {
            let from = Point {
                x: anchor.0 as f64,
                y: anchor.1 as f64,
            };
            let to = if self.modifiers.shift {
                let dx = (cursor.0 - anchor.0) as f64;
                let dy = (cursor.1 - anchor.1) as f64;
                let len = dx.hypot(dy);
                if len > 1e-3 {
                    let snapped = (dy.atan2(dx) / std::f64::consts::FRAC_PI_4).round()
                        * std::f64::consts::FRAC_PI_4;
                    Point {
                        x: from.x + snapped.cos() * len,
                        y: from.y + snapped.sin() * len,
                    }
                } else {
                    Point {
                        x: cursor.0 as f64,
                        y: cursor.1 as f64,
                    }
                }
            } else {
                Point {
                    x: cursor.0 as f64,
                    y: cursor.1 as f64,
                }
            };
            return if mode == Some(ToolMode::Line) {
                Annotation::Line {
                    from,
                    to,
                    color,
                    stroke_width,
                    dashed: false,
                }
            } else {
                Annotation::Arrow {
                    from,
                    to,
                    color,
                    stroke_width,
                    bidirectional: false,
                    curve_offset: None,
                }
            };
        }
        let (x, y, width, height) = if self.modifiers.shift {
            let dx = cursor.0 - anchor.0;
            let dy = cursor.1 - anchor.1;
            let side = dx.abs().max(dy.abs());
            let end_x = if dx >= 0 { anchor.0 + side } else { anchor.0 - side };
            let end_y = if dy >= 0 { anchor.1 + side } else { anchor.1 - side };
            (
                anchor.0.min(end_x) as f64,
                anchor.1.min(end_y) as f64,
                side as f64,
                side as f64,
            )
        } else {
            (
                anchor.0.min(cursor.0) as f64,
                anchor.1.min(cursor.1) as f64,
                (cursor.0 - anchor.0).unsigned_abs() as f64,
                (cursor.1 - anchor.1).unsigned_abs() as f64,
            )
        };
        match tool {
            AnnotationTool::Mosaic => {
                if mode == Some(ToolMode::Blur) {
                    Annotation::Blur {
                        x,
                        y,
                        width,
                        height,
                        sigma: blur_sigma(width, height),
                    }
                } else {
                    Annotation::Mosaic {
                        x,
                        y,
                        width,
                        height,
                        block: mosaic_block(self.scale),
                    }
                }
            }
            AnnotationTool::Ellipse => Annotation::Ellipse {
                x,
                y,
                width,
                height,
                color,
                stroke_width,
                filled: false,
                dashed: false,
            },
            AnnotationTool::Spotlight => Annotation::Spotlight {
                x,
                y,
                width,
                height,
                dim: self.spotlight_dim,
            },
            AnnotationTool::Magnifier => Annotation::Magnifier {
                x,
                y,
                width,
                height,
                zoom: self.magnifier_zoom,
                color,
            },
            AnnotationTool::Bubble => Annotation::Bubble {
                x,
                y,
                width,
                height,
                text: String::new(),
                size: self.resolved_text_size() as f64,
                color,
                tail: None,
            },
            AnnotationTool::Erase => Annotation::Erase {
                x,
                y,
                width,
                height,
                color: self.erase_color.clone(),
            },
            _ => Annotation::Rect {
                x,
                y,
                width,
                height,
                color,
                stroke_width,
                filled: false,
                dashed: false,
                corner_radius: 0.0,
            },
        }
    }

    fn update_draft(&mut self, anchor: (i32, i32), cursor: (i32, i32)) {
        let Some(tool) = self.tool else {
            return;
        };
        if tool.is_freehand() {
            if let Some(Annotation::Pen { points, .. } | Annotation::Highlighter { points, .. }) =
                self.draft.as_mut()
            {
                let last = points.last().copied();
                let reaches = last.is_none_or(|point| {
                    (point.x - cursor.0 as f64).hypot(point.y - cursor.1 as f64) >= 1.0
                });
                if reaches {
                    points.push(Point {
                        x: cursor.0 as f64,
                        y: cursor.1 as f64,
                    });
                }
            }
            return;
        }
        let next = self.draft_for(anchor, cursor);
        self.draft = Some(next);
    }

    /// 松开左键提交草稿:退化图元(与预览 MIN_DRAW_SIZE 同规则)不入栈。
    /// 气泡提交后立即进入文本编辑,输入的文本写回该气泡图元。
    fn commit_draft(&mut self) {
        let Some(mut op) = self.draft.take() else {
            return;
        };
        // 对话气泡单击就放下一块默认大小,不必拖出矩形。拖得够大则沿用拖出的框。
        if let Annotation::Bubble {
            x,
            y,
            width,
            height,
            ..
        } = &mut op
        {
            if width.abs() < f64::from(MIN_DRAW_SIZE) || height.abs() < f64::from(MIN_DRAW_SIZE) {
                let scale = f64::from(self.scale.max(1.0));
                let w = (168.0 * scale).round();
                let h = (76.0 * scale).round();
                let (mut left, mut top) = (*x, *y);
                if let Some(sel) = self.selection {
                    let max_x = sel.x as f64 + sel.width as f64 - w;
                    let max_y = sel.y as f64 + sel.height as f64 - h;
                    left = left.clamp(sel.x as f64, max_x.max(sel.x as f64));
                    top = top.clamp(sel.y as f64, max_y.max(sel.y as f64));
                }
                *x = left;
                *y = top;
                *width = w;
                *height = h;
            }
        }
        if !is_meaningful_draft(&op) {
            return;
        }
        let is_bubble = matches!(op, Annotation::Bubble { .. });
        let index = self.annotations.len();
        let (bubble_x, bubble_y) = match &op {
            Annotation::Bubble { x, y, .. } => (*x, *y),
            _ => (0.0, 0.0),
        };
        self.push_annotation(op);
        if is_bubble {
            // 编辑光标放在气泡内部左上角(栅格化时文本从该处起排);
            // begin_text_edit 会重置回写目标,之后再指向本气泡。
            let pad = 6.0 * f64::from(self.scale.max(1.0));
            self.begin_text_edit(
                (bubble_x + pad).round() as i32,
                (bubble_y + pad).round() as i32,
            );
            self.bubble_edit = Some(index);
        }
    }

    /// 开始拖新选区时清空标注会话:图元、撤销/重做栈与编辑态都属于
    /// 当前选区,避免旧图元落到新选区上;工具与「更多」面板同时复位
    /// (新选区从默认态开始)。
    fn clear_annotations(&mut self) {
        self.tool = None;
        self.more_open = false;
        self.bubble_edit = None;
        if self.annotations.is_empty()
            && self.undo.is_empty()
            && self.redo.is_empty()
            && self.draft.is_none()
            && self.text_edit.is_none()
        {
            return;
        }
        self.annotations.clear();
        self.undo.clear();
        self.redo.clear();
        self.draft = None;
        self.text_edit = None;
        self.revision = self.revision.wrapping_add(1);
    }

    /// 图元入栈并记录撤销动作;新动作清空重做栈。
    fn push_annotation(&mut self, op: Annotation) {
        let index = self.annotations.len();
        self.annotations.push(op.clone());
        self.undo.push(AnnotationEdit::Add { index, op });
        self.redo.clear();
        self.revision = self.revision.wrapping_add(1);
    }

    /// 删除:优先删除光标下的图元,否则删除最近一个;可撤销。
    /// 栈变化后气泡回写索引不再可信,一并失效。
    fn delete_annotation(&mut self) -> bool {
        let index = self
            .annotation_at(self.cursor.0, self.cursor.1)
            .or_else(|| self.annotations.len().checked_sub(1));
        let Some(index) = index else {
            return false;
        };
        self.bubble_edit = None;
        let op = self.annotations.remove(index);
        self.undo.push(AnnotationEdit::Remove { index, op });
        self.redo.clear();
        self.revision = self.revision.wrapping_add(1);
        true
    }

    fn undo_annotation(&mut self) -> bool {
        let Some(edit) = self.undo.pop() else {
            return false;
        };
        // 栈变化后气泡回写索引不再可信,一并失效。
        self.bubble_edit = None;
        match &edit {
            AnnotationEdit::Add { index, .. } => {
                if *index < self.annotations.len() {
                    self.annotations.remove(*index);
                }
            }
            AnnotationEdit::Remove { index, op } => {
                let index = (*index).min(self.annotations.len());
                self.annotations.insert(index, op.clone());
            }
        }
        self.redo.push(edit);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    fn redo_annotation(&mut self) -> bool {
        let Some(edit) = self.redo.pop() else {
            return false;
        };
        // 栈变化后气泡回写索引不再可信,一并失效。
        self.bubble_edit = None;
        match &edit {
            AnnotationEdit::Add { index, op } => {
                let index = (*index).min(self.annotations.len());
                self.annotations.insert(index, op.clone());
            }
            AnnotationEdit::Remove { index, .. } => {
                if *index < self.annotations.len() {
                    self.annotations.remove(*index);
                }
            }
        }
        self.undo.push(edit);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// 横条/快捷键/菜单「标注」动作:工具切换与撤销/重做/删除/更多。
    /// 「标注」仅在即时标注开启时由引擎内部消费(无-op,工具已直接可用)。
    fn apply_annotation_action(&mut self, action: SelectionAction) {
        match action {
            SelectionAction::Annotate => {}
            SelectionAction::Tool(tool) => self.select_tool(tool),
            SelectionAction::Mode(mode) => self.select_mode(mode),
            SelectionAction::More => {
                let has_menu = self
                    .unified_toolbar()
                    .is_some_and(|toolbar| !toolbar.menu.is_empty());
                if has_menu {
                    self.more_open = !self.more_open;
                    self.menu_scroll = 0;
                }
            }
            SelectionAction::Undo => {
                self.undo_annotation();
            }
            SelectionAction::Redo => {
                self.redo_annotation();
            }
            SelectionAction::Delete => {
                self.delete_annotation();
            }
            SelectionAction::ToggleRuler => {
                if self.flags.ruler_entry {
                    self.ruler_active = !self.ruler_active;
                    if self.ruler_active {
                        self.eyedropper_active = false;
                        self.tool = None;
                        self.draft = None;
                    } else {
                        self.ruler_line = None;
                        self.ruler_dragging = false;
                    }
                }
                self.more_open = false;
            }
            SelectionAction::ToggleEyedropper => {
                if self.flags.magnifier && self.flags.eyedropper_entry {
                    self.eyedropper_active = !self.eyedropper_active;
                    if self.eyedropper_active {
                        self.ruler_active = false;
                        self.ruler_line = None;
                        self.ruler_dragging = false;
                        self.tool = None;
                        self.draft = None;
                    }
                }
                self.more_open = false;
            }
            SelectionAction::HistoryPrev => {
                if self.flags.selection_history_entry {
                    self.step_selection_history(false);
                }
                self.more_open = false;
            }
            SelectionAction::HistoryNext => {
                if self.flags.selection_history_entry {
                    self.step_selection_history(true);
                }
                self.more_open = false;
            }
            SelectionAction::CycleColorFormat => {
                if self.flags.color_format_entry {
                    self.color_format = self.color_format.next();
                }
                self.more_open = false;
            }
            _ => {}
        }
    }

    /// 切换工具(再次点击同一工具回到选择模式);被开关关闭的工具、平台无
    /// 文本输入时的文字工具均不可选。从「更多」面板选工具时立即收起面板。
    fn select_tool(&mut self, tool: AnnotationTool) {
        if !self.flags.inline_annotation || self.selection.is_none() {
            return;
        }
        if !self.flags.tools.enabled(tool) {
            return;
        }
        if tool == AnnotationTool::Text && !self.options.text_input {
            return;
        }
        if self.text_edit.is_some() {
            self.commit_text_edit();
        }
        // 横条图标就是该工具的默认模式。已在默认模式时再点一次才取消;
        // 从直线/画笔/模糊点回来时切回默认模式,而不是把工具关掉。
        let on_default = tool
            .default_mode()
            .map(|mode| self.modes.mode_for(tool) == Some(mode))
            .unwrap_or(true);
        if self.tool == Some(tool) && on_default {
            self.tool = None;
        } else {
            if let Some(mode) = tool.default_mode() {
                self.modes = self.modes.set(mode);
            }
            self.tool = Some(tool);
        }
        self.more_open = false;
        self.draft = None;
    }

    fn mode_entry_enabled(&self, mode: ToolMode) -> bool {
        match mode {
            ToolMode::Line => self.flags.mode_line,
            ToolMode::Blur => self.flags.mode_blur,
            _ => true,
        }
    }

    /// 模式入口(直线/画笔/模糊):选中所属保留工具并切换到该等效模式;
    /// 不做再次点击取消(与预览编辑器模式按钮一致)。
    fn select_mode(&mut self, mode: ToolMode) {
        let tool = mode.tool();
        if !self.flags.inline_annotation
            || self.selection.is_none()
            || !self.flags.tools.enabled(tool)
            || !self.mode_entry_enabled(mode)
        {
            return;
        }
        if self.text_edit.is_some() {
            self.commit_text_edit();
        }
        self.modes = self.modes.set(mode);
        self.tool = Some(tool);
        self.more_open = false;
        self.draft = None;
    }

    /// 下一个序号值:取现有序号最大值 + 1(默认从 `number_start` 起),
    /// 撤销/删除后重放不会与剩余序号重复。
    fn next_number_value(&self) -> u32 {
        let max = self
            .annotations
            .iter()
            .filter_map(|op| match op {
                Annotation::Number { value, .. } => Some(*value),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        max.max(self.options.number_start.saturating_sub(1))
            .saturating_add(1)
    }

    /// 光标下最上层图元的索引(按外接框判定;用于删除)。
    fn annotation_at(&self, x: i32, y: i32) -> Option<usize> {
        self.annotations
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, op)| {
                let (min_x, min_y, max_x, max_y) = annotation_bounds(op)?;
                ((x as f64) >= min_x
                    && (x as f64) <= max_x
                    && (y as f64) >= min_y
                    && (y as f64) <= max_y)
                    .then_some(index)
            })
    }

    fn begin_text_edit(&mut self, x: i32, y: i32) {
        // 新编辑会话的目标永远是新建文字图元;重置气泡回写目标,
        // 防御残留索引把本次输入写回旧气泡。
        self.bubble_edit = None;
        self.text_edit = Some(TextEdit {
            x,
            y,
            text: String::new(),
            cursor: 0,
            preedit: String::new(),
        });
    }

    fn insert_text(&mut self, text: &str) {
        let Some(edit) = self.text_edit.as_mut() else {
            return;
        };
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let cleaned: String = normalized
            .chars()
            .filter(|ch| !ch.is_control() || *ch == '\n')
            .collect();
        edit.insert(&cleaned);
    }

    /// 提交文本编辑:空白文本丢弃;Enter/切换工具/点击别处都会提交。
    /// 气泡绘制后的编辑会话把文本写回该气泡图元,而不是新建文字图元。
    fn commit_text_edit(&mut self) {
        let Some(edit) = self.text_edit.take() else {
            return;
        };
        // 组合串仅供预览。点击别处或切换工具时不能把尚未选词的拼音写入标注。
        let text = edit.text;
        if text.trim().is_empty() {
            self.bubble_edit = None;
            return;
        }
        if let Some(index) = self.bubble_edit.take() {
            let size = self.resolved_text_size() as f64;
            if let Some(Annotation::Bubble {
                text: slot,
                size: slot_size,
                ..
            }) = self.annotations.get_mut(index)
            {
                *slot = text;
                *slot_size = size;
                self.revision = self.revision.wrapping_add(1);
                return;
            }
        }
        let size = self.resolved_text_size() as f64;
        let color = self.options.color.clone();
        self.push_annotation(Annotation::Text {
            x: edit.x as f64,
            y: edit.y as f64,
            text,
            size,
            color,
            background: false,
            stroke: false,
            shadow: false,
        });
    }

    /// 录屏按钮,或录屏入口里的「标注」,在交给壳之前先按格式校验。
    /// 不是录屏确认时返回 None,调用方按原动作继续。
    fn recording_confirm_outcome(&mut self, action: SelectionAction) -> Option<EngineOutcome> {
        let gated = match action {
            SelectionAction::Recording => self.flags.record_format.is_some(),
            SelectionAction::Annotate => {
                self.flags.recording_entry && self.flags.record_format.is_some()
            }
            _ => false,
        };
        if !gated {
            return None;
        }
        let before = self.selection;
        Some(match self.gate_recording_rect() {
            Ok(rect) => self.confirm_yielded_recording(before, rect, EngineOutcome::Action(action)),
            Err(message) => self.hold_rejected_recording(message),
        })
    }

    /// 让位改变了矩形时先留在选区上,确认前看到的尺寸就是成片尺寸。
    fn confirm_yielded_recording(
        &mut self,
        before: Option<PhysicalRect>,
        rect: PhysicalRect,
        ready: EngineOutcome,
    ) -> EngineOutcome {
        if before == Some(rect) {
            return ready;
        }
        self.notice = Some(cropmark_core::i18n::t("record.selection.yielded"));
        self.more_open = false;
        EngineOutcome::Redraw
    }

    /// 格式放不下:说明原因,选区留在调整后的矩形,不向壳交出终态。
    fn hold_rejected_recording(&mut self, message: String) -> EngineOutcome {
        self.notice = Some(message);
        self.more_open = false;
        self.state = if self.selection.is_some() {
            EngineState::Selected
        } else {
            EngineState::Idle
        };
        EngineOutcome::Redraw
    }

    /// 按格式、边框和控制条收成将要录下的矩形。失败时选区留在原处并说明原因。
    fn gate_recording_rect(&mut self) -> Result<PhysicalRect, String> {
        let Some(rect) = self.selection else {
            return Err(cropmark_core::i18n::t("error.record.region"));
        };
        match self.planned_recording_rect(rect) {
            Ok(next) => {
                self.selection = Some(next);
                Ok(next)
            }
            Err(message) => {
                if let Some(current) = self.selection {
                    if let Some(format) = self.flags.record_format {
                        let adjusted = cropmark_core::record::RecordRegion::new(
                            current.x,
                            current.y,
                            current.width,
                            current.height,
                        )
                        .adjusted_for_format(format);
                        if adjusted.width >= MIN_SELECTION_SIZE
                            && adjusted.height >= MIN_SELECTION_SIZE
                        {
                            self.selection = Some(PhysicalRect {
                                x: adjusted.x,
                                y: adjusted.y,
                                width: adjusted.width,
                                height: adjusted.height,
                            });
                        }
                    }
                }
                Err(message)
            }
        }
    }

    /// 拖动时就把选区收成成片矩形,确认前看到的尺寸就是将要录下的范围。
    fn snap_record_rect(&self, rect: PhysicalRect) -> Option<PhysicalRect> {
        if self.flags.record_format.is_some() && self.flags.recording_entry {
            if let Ok(next) = self.planned_recording_rect(rect) {
                if next.width >= MIN_SELECTION_SIZE && next.height >= MIN_SELECTION_SIZE {
                    return Some(next);
                }
            }
            // 边框或格式仍放不下时保留偶数矩形,确认时再说明原因并留在选区上。
        }
        if !self.flags.record_even {
            return Some(rect);
        }
        let width = rect.width & !1;
        let height = rect.height & !1;
        if width < MIN_SELECTION_SIZE || height < MIN_SELECTION_SIZE {
            return None;
        }
        Some(PhysicalRect {
            width,
            height,
            ..rect
        })
    }

    /// 与原生录制会话 (`record::native_chrome::plan`) 对齐的录制区域校验：
    /// 仅做编码器要求的偶数像素对齐与尺寸上限验证，绝不再调用旧版 `plan_recording_chrome`
    /// 静默向内裁切选区高度。
    fn planned_recording_rect(&self, rect: PhysicalRect) -> Result<PhysicalRect, String> {
        let Some(format) = self.flags.record_format else {
            return Ok(rect);
        };
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            f64::from(self.scale)
        } else {
            1.0
        };
        let monitor = super::geometry::MonitorGeom {
            id: String::new(),
            logical_x: 0,
            logical_y: 0,
            logical_width: self.width,
            logical_height: self.height,
            physical_x: 0,
            physical_y: 0,
            physical_width: self.width,
            physical_height: self.height,
            scale,
        };
        let region = cropmark_core::record::RecordRegion::new(rect.x, rect.y, rect.width, rect.height);
        match cropmark_core::record::native_chrome::plan(region, &monitor) {
            Some(plan) => match plan.capture.for_format(format) {
                Ok(capture) => Ok(PhysicalRect {
                    x: capture.x,
                    y: capture.y,
                    width: capture.width,
                    height: capture.height,
                }),
                Err(error) => Err(error.user_message()),
            },
            None => Err(cropmark_core::i18n::t("error.record.region")),
        }
    }

    fn assign_selection(&mut self, rect: PhysicalRect) {
        self.selection = self.snap_record_rect(rect);
    }

    fn hit_style(&self, x: i32, y: i32) -> Option<composer::StyleChip> {
        if self.more_open || self.state == EngineState::Menu {
            return None;
        }
        let tool = self.tool?;
        let selection = self.selection?;
        let toolbar = self.unified_toolbar()?;
        let strip =
            composer::style_strip(self.metrics(), toolbar.panel, selection, self.size(), tool)?;
        strip
            .chips
            .into_iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(chip, _)| chip)
    }

    fn apply_style(&mut self, chip: composer::StyleChip) {
        match chip {
            composer::StyleChip::Mode(mode) => self.select_mode(mode),
            composer::StyleChip::Color(color) => self.options.color = color.to_string(),
            composer::StyleChip::Width(width) => self.options.stroke_width = Some(width),
            composer::StyleChip::TextSize(size) => self.options.text_size = Some(size),
            composer::StyleChip::NumberStep(step) => {
                let next = self.options.number_start as i32 + step;
                self.options.number_start = next.clamp(
                    cropmark_core::MIN_NUMBER_START as i32,
                    cropmark_core::MAX_NUMBER_START as i32,
                ) as u32;
            }
            composer::StyleChip::NumberValue => {}
            composer::StyleChip::Zoom(zoom) => self.magnifier_zoom = zoom,
            composer::StyleChip::Dim(dim) => self.spotlight_dim = dim,
            composer::StyleChip::Sticker(id) => self.sticker_id = id.to_string(),
            composer::StyleChip::Erase(color) => {
                self.erase_color = color.map(str::to_string);
            }
        }
    }

    pub fn confirm_delay_ms(&self) -> u64 {
        self.flags.confirm_delay_ms
    }

    fn drag_rect(anchor: (i32, i32), current: (i32, i32), screen: (i32, i32)) -> PhysicalRect {
        let x0 = anchor.0.min(current.0).max(0);
        let x1 = anchor.0.max(current.0).min(screen.0 - 1);
        let y0 = anchor.1.min(current.1).max(0);
        let y1 = anchor.1.max(current.1).min(screen.1 - 1);
        PhysicalRect {
            x: x0 as u32,
            y: y0 as u32,
            width: (x1 - x0 + 1).max(1) as u32,
            height: (y1 - y0 + 1).max(1) as u32,
        }
    }

    /// 拖选约束：Shift 锁定 1:1 正方形，Alt 以起点为中心对称扩展（两者可组合，始终钳制在屏幕内）。
    fn drag_rect_constrained(
        anchor: (i32, i32),
        current: (i32, i32),
        screen: (i32, i32),
        lock_square: bool,
        centered: bool,
    ) -> PhysicalRect {
        if centered {
            let max_hx = anchor.0.max(0).min((screen.0 - 1 - anchor.0).max(0));
            let max_hy = anchor.1.max(0).min((screen.1 - 1 - anchor.1).max(0));
            let mut hx = (current.0 - anchor.0).abs();
            let mut hy = (current.1 - anchor.1).abs();
            if lock_square {
                let side = hx.max(hy).min(max_hx).min(max_hy);
                hx = side;
                hy = side;
            } else {
                hx = hx.min(max_hx);
                hy = hy.min(max_hy);
            }
            return Self::drag_rect(
                (anchor.0 - hx, anchor.1 - hy),
                (anchor.0 + hx, anchor.1 + hy),
                screen,
            );
        }
        if !lock_square {
            return Self::drag_rect(anchor, current, screen);
        }
        let dx = current.0 - anchor.0;
        let dy = current.1 - anchor.1;
        let sx = if dx < 0 { -1 } else { 1 };
        let sy = if dy < 0 { -1 } else { 1 };
        let side = dx.abs().max(dy.abs());
        let max_x = if sx > 0 {
            (screen.0 - 1 - anchor.0).max(0)
        } else {
            anchor.0.max(0)
        };
        let max_y = if sy > 0 {
            (screen.1 - 1 - anchor.1).max(0)
        } else {
            anchor.1.max(0)
        };
        let clamped = side.min(max_x).min(max_y);
        Self::drag_rect(
            anchor,
            (anchor.0 + sx * clamped, anchor.1 + sy * clamped),
            screen,
        )
    }

    fn is_corner_handle(handle: HandleKind) -> bool {
        matches!(
            handle,
            HandleKind::NorthWest
                | HandleKind::NorthEast
                | HandleKind::SouthEast
                | HandleKind::SouthWest
        )
    }

    /// 按住 Shift 拖拽四角手柄时锁定拖拽起点 `origin` 的原始纵横比，固定对角锚点并钳制屏内。
    fn resize_by_corner_locked(
        origin: PhysicalRect,
        handle: HandleKind,
        cursor: (i32, i32),
        screen: (i32, i32),
    ) -> PhysicalRect {
        let min_size = MIN_SELECTION_SIZE as i32;
        let x0 = origin.x as i32;
        let y0 = origin.y as i32;
        let x1 = x0 + origin.width as i32 - 1;
        let y1 = y0 + origin.height as i32 - 1;
        let (ax, ay, sx, sy) = match handle {
            HandleKind::SouthEast => (x0, y0, 1, 1),
            HandleKind::NorthWest => (x1, y1, -1, -1),
            HandleKind::NorthEast => (x0, y1, 1, -1),
            HandleKind::SouthWest => (x1, y0, -1, 1),
            _ => return Self::resize_by_handle(origin, handle, cursor, screen),
        };
        let max_w = if sx > 0 {
            (screen.0 - ax).max(min_size)
        } else {
            (ax + 1).max(min_size)
        };
        let max_h = if sy > 0 {
            (screen.1 - ay).max(min_size)
        } else {
            (ay + 1).max(min_size)
        };
        let ratio = f64::from(origin.width.max(1)) / f64::from(origin.height.max(1));
        let raw_w = ((cursor.0 - ax) * sx + 1).max(min_size);
        let raw_h = ((cursor.1 - ay) * sy + 1).max(min_size);
        let scale_w = f64::from(raw_w) / f64::from(origin.width.max(1));
        let scale_h = f64::from(raw_h) / f64::from(origin.height.max(1));
        let (desired_w, desired_h) = if scale_w >= scale_h {
            let w = f64::from(raw_w);
            (w, (w / ratio).max(f64::from(min_size)))
        } else {
            let h = f64::from(raw_h);
            ((h * ratio).max(f64::from(min_size)), h)
        };
        let fit = (f64::from(max_w) / desired_w)
            .min(f64::from(max_h) / desired_h)
            .min(1.0);
        let final_w = (desired_w * fit)
            .round()
            .clamp(f64::from(min_size), f64::from(max_w)) as i32;
        let final_h = (desired_h * fit)
            .round()
            .clamp(f64::from(min_size), f64::from(max_h)) as i32;
        let end_x = ax + sx * (final_w - 1);
        let end_y = ay + sy * (final_h - 1);
        Self::drag_rect((ax, ay), (end_x, end_y), screen)
    }

    fn resize_by_handle(
        rect: PhysicalRect,
        handle: HandleKind,
        cursor: (i32, i32),
        screen: (i32, i32),
    ) -> PhysicalRect {
        let min = MIN_SELECTION_SIZE as i32 - 1;
        let (mut x0, mut y0) = (rect.x as i32, rect.y as i32);
        let (mut x1, mut y1) = (x0 + rect.width as i32 - 1, y0 + rect.height as i32 - 1);
        match handle {
            HandleKind::NorthWest => {
                x0 = cursor.0.clamp(0, x1 - min);
                y0 = cursor.1.clamp(0, y1 - min);
            }
            HandleKind::North => y0 = cursor.1.clamp(0, y1 - min),
            HandleKind::NorthEast => {
                x1 = cursor.0.clamp(x0 + min, screen.0 - 1);
                y0 = cursor.1.clamp(0, y1 - min);
            }
            HandleKind::East => x1 = cursor.0.clamp(x0 + min, screen.0 - 1),
            HandleKind::SouthEast => {
                x1 = cursor.0.clamp(x0 + min, screen.0 - 1);
                y1 = cursor.1.clamp(y0 + min, screen.1 - 1);
            }
            HandleKind::South => y1 = cursor.1.clamp(y0 + min, screen.1 - 1),
            HandleKind::SouthWest => {
                x0 = cursor.0.clamp(0, x1 - min);
                y1 = cursor.1.clamp(y0 + min, screen.1 - 1);
            }
            HandleKind::West => x0 = cursor.0.clamp(0, x1 - min),
        }
        PhysicalRect {
            x: x0 as u32,
            y: y0 as u32,
            width: (x1 - x0 + 1) as u32,
            height: (y1 - y0 + 1) as u32,
        }
    }

    /// 边缘拉伸:只沿该边法向轴调整,钳制画布内、最小尺寸约束与手柄一致。
    fn resize_by_edge(
        rect: PhysicalRect,
        edge: EdgeKind,
        cursor: (i32, i32),
        screen: (i32, i32),
    ) -> PhysicalRect {
        let min = MIN_SELECTION_SIZE as i32 - 1;
        let (mut x0, mut y0) = (rect.x as i32, rect.y as i32);
        let (mut x1, mut y1) = (x0 + rect.width as i32 - 1, y0 + rect.height as i32 - 1);
        match edge {
            EdgeKind::North => y0 = cursor.1.clamp(0, y1 - min),
            EdgeKind::South => y1 = cursor.1.clamp(y0 + min, screen.1 - 1),
            EdgeKind::West => x0 = cursor.0.clamp(0, x1 - min),
            EdgeKind::East => x1 = cursor.0.clamp(x0 + min, screen.0 - 1),
        }
        PhysicalRect {
            x: x0 as u32,
            y: y0 as u32,
            width: (x1 - x0 + 1) as u32,
            height: (y1 - y0 + 1) as u32,
        }
    }

    fn translate(rect: PhysicalRect, dx: i32, dy: i32, screen: (i32, i32)) -> PhysicalRect {
        let x = (rect.x as i32 + dx).clamp(0, (screen.0 - rect.width as i32).max(0));
        let y = (rect.y as i32 + dy).clamp(0, (screen.1 - rect.height as i32).max(0));
        PhysicalRect {
            x: x as u32,
            y: y as u32,
            width: rect.width,
            height: rect.height,
        }
    }

    /// 横条内部动作(工具/撤销/重做/删除/更多)与「标注」入口:引擎内部消费,
    /// 壳不解释。关闭即时标注时「标注」不属于内部动作,继续交回会话层进预览
    /// 编辑器。
    fn is_internal_annotation_action(&self, action: SelectionAction) -> bool {
        match action {
            SelectionAction::Tool(_) | SelectionAction::Mode(_) => true,
            SelectionAction::Undo
            | SelectionAction::Redo
            | SelectionAction::Delete
            | SelectionAction::More
            | SelectionAction::ToggleRuler
            | SelectionAction::ToggleEyedropper
            | SelectionAction::HistoryPrev
            | SelectionAction::HistoryNext
            | SelectionAction::CycleColorFormat => true,
            SelectionAction::Annotate => self.flags.inline_annotation,
            _ => false,
        }
    }
}

/// 拖动草稿是否达到入栈下限;与预览编辑器 `MIN_DRAW_SIZE`/折线长度规则一致。
fn is_meaningful_draft(op: &Annotation) -> bool {
    match op {
        Annotation::Arrow { from, to, .. } | Annotation::Line { from, to, .. } => {
            (from.x - to.x).hypot(from.y - to.y) >= f64::from(MIN_DRAW_SIZE)
        }
        Annotation::Rect { width, height, .. }
        | Annotation::Ellipse { width, height, .. }
        | Annotation::Mosaic { width, height, .. }
        | Annotation::Blur { width, height, .. }
        | Annotation::Spotlight { width, height, .. }
        | Annotation::Magnifier { width, height, .. }
        | Annotation::Bubble { width, height, .. }
        | Annotation::Erase { width, height, .. } => {
            width.abs() >= f64::from(MIN_DRAW_SIZE) && height.abs() >= f64::from(MIN_DRAW_SIZE)
        }
        Annotation::Sticker { width, height, .. } => {
            width.abs() >= f64::from(MIN_DRAW_SIZE) && height.abs() >= f64::from(MIN_DRAW_SIZE)
        }
        Annotation::Pen { points, .. } | Annotation::Highlighter { points, .. } => {
            polyline_length(points) >= 1.0
        }
        _ => op.is_exportable(),
    }
}

fn polyline_length(points: &[Point]) -> f64 {
    points
        .windows(2)
        .map(|pair| (pair[1].x - pair[0].x).hypot(pair[1].y - pair[0].y))
        .sum()
}

/// 马赛克块边长(物理像素):与预览 `mosaicBlock()` 同规则,随冻结帧 scale。
fn mosaic_block(scale: f32) -> u32 {
    (12.0 * scale.max(1.0)).round().max(8.0) as u32
}

/// 模糊强度:与预览 `blurSigma()` 同规则(区域短边自适应,3–48)。
fn blur_sigma(width: f64, height: f64) -> f64 {
    (width.min(height) / 8.0).clamp(3.0, 48.0).round()
}

/// 图元外接框(命中删除用);文本按标注自带字号测量。
fn annotation_bounds(op: &Annotation) -> Option<(f64, f64, f64, f64)> {
    let rect_bounds = |x: f64, y: f64, width: f64, height: f64| {
        let (x0, x1) = if width < 0.0 {
            (x + width, x)
        } else {
            (x, x + width)
        };
        let (y0, y1) = if height < 0.0 {
            (y + height, y)
        } else {
            (y, y + height)
        };
        (x0, y0, x1, y1)
    };
    match op {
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
        } => Some(rect_bounds(*x, *y, *width, *height)),
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            tail,
            ..
        } => {
            let geom = cropmark_imaging::annotate::bubble_geometry(*x, *y, *width, *height, *tail);
            Some((
                geom.x.min(geom.apex.0),
                geom.y.min(geom.apex.1),
                (geom.x + geom.width).max(geom.apex.0),
                (geom.y + geom.height).max(geom.apex.1),
            ))
        }
        Annotation::Arrow {
            from,
            to,
            curve_offset,
            ..
        } => {
            let samples = cropmark_imaging::annotate::sample_arrow_points(*from, *to, *curve_offset, 16);
            let first = samples.first()?;
            let mut bounds = (first.x, first.y, first.x, first.y);
            for point in &samples {
                bounds.0 = bounds.0.min(point.x);
                bounds.1 = bounds.1.min(point.y);
                bounds.2 = bounds.2.max(point.x);
                bounds.3 = bounds.3.max(point.y);
            }
            Some(bounds)
        }
        Annotation::Line { from, to, .. } => Some((
            from.x.min(to.x),
            from.y.min(to.y),
            from.x.max(to.x),
            from.y.max(to.y),
        )),
        Annotation::Ruler { x1, y1, x2, y2, .. } => {
            Some((x1.min(*x2), y1.min(*y2), x1.max(*x2), y1.max(*y2)))
        }
        Annotation::Text {
            x, y, text, size, ..
        } => {
            let size = (*size as f32).max(10.0);
            let (width, height) = text::measure_multiline(text, size)
                .unwrap_or((0.0, text::line_height(size)));
            Some((*x, *y, x + width as f64, y + height as f64))
        }
        Annotation::Number { x, y, size, .. } => {
            let radius = (*size * 0.5).clamp(7.0, 64.0);
            Some((*x - radius, *y - radius, *x + radius, *y + radius))
        }
        Annotation::Pen { points, .. } | Annotation::Highlighter { points, .. } => {
            let first = points.first()?;
            let mut bounds = (first.x, first.y, first.x, first.y);
            for point in points {
                bounds.0 = bounds.0.min(point.x);
                bounds.1 = bounds.1.min(point.y);
                bounds.2 = bounds.2.max(point.x);
                bounds.3 = bounds.3.max(point.y);
            }
            Some(bounds)
        }
        Annotation::MosaicBrush { points, radius, .. }
        | Annotation::BlurBrush { points, radius, .. } => {
            let first = points.first()?;
            let r = radius.abs();
            let mut bounds = (first.x, first.y, first.x, first.y);
            for point in points {
                bounds.0 = bounds.0.min(point.x);
                bounds.1 = bounds.1.min(point.y);
                bounds.2 = bounds.2.max(point.x);
                bounds.3 = bounds.3.max(point.y);
            }
            Some((bounds.0 - r, bounds.1 - r, bounds.2 + r, bounds.3 + r))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snap::{SnapCapability, SnapContext, SnapHit, SnapKind, SnapProvider, SnapRect, SnapStack};

    fn drag(engine: &mut SelectionEngine, from: (i32, i32), to: (i32, i32)) {
        engine.handle_event(InputEvent::LeftDown { x: from.0, y: from.1 });
        engine.handle_event(InputEvent::PointerMove { x: to.0, y: to.1 });
        engine.handle_event(InputEvent::LeftUp { x: to.0, y: to.1 });
    }

    #[test]
    fn selection_drag_resize_aspect_and_cancel_confirm_state_machine() {
        let mut engine = SelectionEngine::new(
            640,
            480,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        );
        // Drag create & clamp inside frame bounds.
        drag(&mut engine, (40, 50), (240, 200));
        let rect = engine.selection().expect("drag must produce selection");
        assert_eq!(rect, PhysicalRect { x: 40, y: 50, width: 201, height: 151 });

        // Arrow nudge & Shift fast nudge move selection without resizing.
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowRight, shift: false });
        assert_eq!(engine.selection().unwrap().x, 41);
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowDown, shift: true });
        assert_eq!(engine.selection().unwrap().y, 60);

        // Resize via bottom-right handle (inclusive drag).
        let before = engine.selection().unwrap();
        let br = ((before.x + before.width - 1) as i32, (before.y + before.height - 1) as i32);
        drag(&mut engine, br, (br.0 + 30, br.1 + 20));
        let resized = engine.selection().unwrap();
        assert_eq!(resized.width, before.width + 30);
        assert_eq!(resized.height, before.height + 20);

        // Enter confirms current selection; Esc cancels.
        assert_eq!(
            engine.handle_event(InputEvent::Key { key: LogicalKey::Enter, shift: false }),
            EngineOutcome::Confirmed(resized)
        );
        assert_eq!(
            engine.handle_event(InputEvent::Key { key: LogicalKey::Escape, shift: false }),
            EngineOutcome::Cancelled
        );

        // Double-click inside selection within double-click window triggers quick Copy action.
        let mut dbl = SelectionEngine::new(
            640,
            480,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        );
        dbl.set_test_clock_ms(1000);
        drag(&mut dbl, (60, 60), (260, 220));
        assert!(dbl.selection().is_some());
        dbl.set_test_clock_ms(1500);
        dbl.handle_event(InputEvent::LeftDown { x: 150, y: 140 });
        dbl.handle_event(InputEvent::LeftUp { x: 150, y: 140 });
        dbl.set_test_clock_ms(1650);
        dbl.handle_event(InputEvent::LeftDown { x: 150, y: 140 });
        assert_eq!(
            dbl.handle_event(InputEvent::LeftUp { x: 150, y: 140 }),
            EngineOutcome::Action(SelectionAction::Copy)
        );
    }

    #[test]
    fn selection_snap_hover_wheel_hierarchy_and_click_lock_transition() {
        #[derive(Debug)]
        struct StackProvider;
        impl SnapProvider for StackProvider {
            fn capability(&self) -> SnapCapability {
                SnapCapability::Full
            }
            fn hit(&self, _context: SnapContext, _x: i32, _y: i32) -> SnapStack {
                SnapStack::new(vec![
                    SnapHit {
                        kind: SnapKind::Control,
                        rect: SnapRect::new(100, 100, 80, 40),
                        label: Some("btn".into()),
                    },
                    SnapHit {
                        kind: SnapKind::Window,
                        rect: SnapRect::new(50, 50, 400, 300),
                        label: Some("Main".into()),
                    },
                ])
            }
        }
        static PROVIDER: StackProvider = StackProvider;

        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        )
        .with_snap(&PROVIDER, SnapContext::new((0, 0), (0, 0), 1.0));

        // Hover triggers snap query; applying result highlights deepest control.
        engine.handle_event(InputEvent::PointerMove { x: 120, y: 115 });
        let req = engine.take_snap_request().expect("hover must queue snap request");
        let stack = PROVIDER.hit(SnapContext::new((0, 0), (0, 0), 1.0), 120, 115);
        assert!(engine.apply_snap_result(crate::snap::SnapResult {
            generation: req.generation,
            cursor: req.cursor,
            stack,
        }));
        assert_eq!(
            engine.scene().snap_highlight,
            Some(PhysicalRect { x: 100, y: 100, width: 80, height: 40 })
        );

        // Wheel steps up to parent window and back down to child control.
        engine.handle_event(InputEvent::Wheel { delta: 120 });
        assert_eq!(
            engine.scene().snap_highlight,
            Some(PhysicalRect { x: 50, y: 50, width: 400, height: 300 })
        );
        engine.handle_event(InputEvent::Wheel { delta: -120 });
        assert_eq!(
            engine.scene().snap_highlight,
            Some(PhysicalRect { x: 100, y: 100, width: 80, height: 40 })
        );

        // Single click without drag locks the snapped highlight as active selection.
        engine.handle_event(InputEvent::LeftDown { x: 120, y: 115 });
        engine.handle_event(InputEvent::LeftUp { x: 120, y: 115 });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 100, y: 100, width: 80, height: 40 })
        );
    }

    #[test]
    fn selection_recording_even_region_and_window_mode_contracts() {
        // 1) Recording mode enforces even dimensions for H.264/MP4 and keeps fullscreen 1:1.
        let mut rec = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                record_even: true,
                inline_annotation: false,
                recording: true,
                recording_entry: true,
                record_format: Some(cropmark_core::record::RecordFormat::Mp4),
                record_fps: 30,
                ..FeatureFlags::default()
            },
        );
        drag(&mut rec, (10, 12), (110, 62));
        let sel = rec.selection().expect("recording selection");
        assert_eq!(sel.width % 2, 0);
        assert_eq!(sel.height % 2, 0);
        assert!(sel.width >= MIN_SELECTION_SIZE && sel.height >= MIN_SELECTION_SIZE);

        let mut full = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                record_even: true,
                inline_annotation: false,
                recording: true,
                recording_entry: true,
                record_format: Some(cropmark_core::record::RecordFormat::Mp4),
                ..FeatureFlags::default()
            },
        );
        drag(&mut full, (0, 0), (799, 599));
        assert_eq!(full.selection(), Some(PhysicalRect { x: 0, y: 0, width: 800, height: 600 }));

        // 2) Window picker mode hover -> click lock -> shadow toggle -> Enter confirms WindowSelected.
        let windows = vec![
            WorkspaceWindow {
                id: "w1".into(),
                app_name: "Editor".into(),
                title: "main.rs".into(),
                monitor_id: "m1".into(),
                monitor_label: "Display 1".into(),
                raw_width: 300,
                raw_height: 220,
                rect: Some(PhysicalRect { x: 20, y: 20, width: 300, height: 220 }),
            },
            WorkspaceWindow {
                id: "w2".into(),
                app_name: "Terminal".into(),
                title: "pwsh".into(),
                monitor_id: "m1".into(),
                monitor_label: "Display 1".into(),
                raw_width: 320,
                raw_height: 240,
                rect: Some(PhysicalRect { x: 360, y: 40, width: 320, height: 240 }),
            },
        ];
        let mut win_eng = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                window_shadow: true,
                ..FeatureFlags::default()
            },
        )
        .with_workspace(WorkspaceRequest {
            mode: WorkspaceMode::Window,
            windows,
        });
        win_eng.handle_event(InputEvent::PointerMove { x: 400, y: 100 });
        win_eng.handle_event(InputEvent::LeftDown { x: 400, y: 100 });
        win_eng.handle_event(InputEvent::LeftUp { x: 400, y: 100 });
        assert!(win_eng.window_shadow());
        win_eng.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Spotlight),
            shift: false,
        });
        assert!(!win_eng.window_shadow());
        assert_eq!(
            win_eng.handle_event(InputEvent::Key { key: LogicalKey::Enter, shift: false }),
            EngineOutcome::WindowSelected(1)
        );
    }

    #[test]
    fn selection_annotations_text_edit_undo_redo_and_evdev_keys() {
        let mut engine = SelectionEngine::new(800, 600, FeatureFlags::default())
            .with_annotation_options(AnnotationOptions {
                text_input: true,
                ..Default::default()
            });
        drag(&mut engine, (40, 40), (540, 440));
        assert!(engine.selection().is_some());

        // Draw a rectangle annotation, verify count, then Undo & Redo.
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Rect),
            shift: false,
        });
        drag(&mut engine, (80, 80), (220, 180));
        assert_eq!(engine.annotations().len(), 1);
        engine.handle_event(InputEvent::Key { key: LogicalKey::Undo, shift: false });
        assert_eq!(engine.annotations().len(), 0);
        engine.handle_event(InputEvent::Key { key: LogicalKey::Redo, shift: false });
        assert_eq!(engine.annotations().len(), 1);

        // Inline text tool insert + backspace + commit.
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Text),
            shift: false,
        });
        engine.handle_event(InputEvent::LeftDown { x: 120, y: 240 });
        engine.handle_event(InputEvent::LeftUp { x: 120, y: 240 });
        engine.handle_event(InputEvent::Text("Hi!".into()));
        engine.handle_event(InputEvent::Key { key: LogicalKey::Delete, shift: false });
        engine.handle_event(InputEvent::Key { key: LogicalKey::Enter, shift: false });
        assert_eq!(engine.annotations().len(), 2);

        // Linux evdev key & text mapping shared by Wayland shell.
        assert_eq!(logical_key_from_evdev(1), Some(LogicalKey::Escape));
        assert_eq!(logical_key_from_evdev(28), Some(LogicalKey::Enter));
        assert_eq!(logical_key_from_evdev(30), Some(LogicalKey::Tool(AnnotationTool::Arrow)));
        assert_eq!(evdev_text(30, false), Some('a'));
        assert_eq!(evdev_text(30, true), Some('A'));
        assert!(logical_key_from_evdev(0).is_none());
    }

    #[test]
    fn selection_four_edge_independent_keyboard_resize_and_discoverable_actions() {
        let mut engine = SelectionEngine::new(
            960,
            640,
            FeatureFlags {
                inline_annotation: true,
                magnifier: true,
                ..FeatureFlags::default()
            },
        )
        .with_selection_history(vec![
            PhysicalRect { x: 20, y: 20, width: 120, height: 90 },
            PhysicalRect { x: 200, y: 120, width: 300, height: 200 },
        ]);

        drag(&mut engine, (100, 100), (299, 249));
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 100, y: 100, width: 200, height: 150 })
        );

        // Ctrl + Arrow adjusts right & bottom edges only (x/y fixed).
        engine.handle_event(InputEvent::ModifiersChanged {
            ctrl: true,
            alt: false,
            shift: false,
        });
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowRight, shift: false });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 100, y: 100, width: 201, height: 150 })
        );
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowDown, shift: true });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 100, y: 100, width: 201, height: 160 })
        );
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowLeft, shift: false });
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowUp, shift: true });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 100, y: 100, width: 200, height: 150 })
        );

        // Alt + Arrow adjusts left & top edges only (right=300, bottom=250 stay fixed).
        engine.handle_event(InputEvent::ModifiersChanged {
            ctrl: false,
            alt: true,
            shift: false,
        });
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowLeft, shift: false });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 99, y: 100, width: 201, height: 150 })
        );
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowUp, shift: true });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 99, y: 90, width: 201, height: 160 })
        );
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowRight, shift: false });
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowDown, shift: true });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 100, y: 100, width: 200, height: 150 })
        );

        // Alt + ArrowLeft clamps cleanly at x=0 without moving right edge.
        engine.handle_event(InputEvent::ModifiersChanged {
            ctrl: false,
            alt: false,
            shift: false,
        });
        drag(&mut engine, (2, 2), (51, 51));
        engine.handle_event(InputEvent::ModifiersChanged {
            ctrl: false,
            alt: true,
            shift: false,
        });
        engine.handle_event(InputEvent::Key { key: LogicalKey::ArrowLeft, shift: true });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 0, y: 2, width: 52, height: 50 })
        );
        engine.handle_event(InputEvent::ModifiersChanged {
            ctrl: false,
            alt: false,
            shift: false,
        });

        // Discoverable More panel exposes Ruler / Eyedropper / ColorFormat / HistoryPrev / HistoryNext
        // and clicking each entry works via mouse without relying solely on memorized shortcuts.
        let toolbar = engine.unified_toolbar().expect("toolbar");
        for expected in [
            SelectionAction::ToggleRuler,
            SelectionAction::ToggleEyedropper,
            SelectionAction::CycleColorFormat,
            SelectionAction::HistoryPrev,
            SelectionAction::HistoryNext,
        ] {
            assert!(
                toolbar.menu.contains(&expected),
                "expected {:?} in toolbar.menu",
                expected
            );
        }

        let click_more_item = |eng: &mut SelectionEngine, target: SelectionAction| {
            let tb = eng.unified_toolbar().expect("tb");
            let (_, more_rect) = tb
                .buttons
                .iter()
                .rev()
                .find(|(a, _)| *a == SelectionAction::More)
                .copied()
                .expect("more btn");
            let (mx, my) = more_rect.center();
            eng.handle_event(InputEvent::PointerMove { x: mx, y: my });
            eng.handle_event(InputEvent::LeftDown { x: mx, y: my });
            eng.handle_event(InputEvent::LeftUp { x: mx, y: my });
            let (_, items) = eng.more_panel().expect("more panel open");
            let (_, rect) = items
                .into_iter()
                .find(|(a, _)| *a == target)
                .expect("target item in more panel");
            let (ix, iy) = rect.center();
            eng.handle_event(InputEvent::PointerMove { x: ix, y: iy });
            eng.handle_event(InputEvent::LeftDown { x: ix, y: iy });
            eng.handle_event(InputEvent::LeftUp { x: ix, y: iy });
        };

        assert!(!engine.ruler_active());
        click_more_item(&mut engine, SelectionAction::ToggleRuler);
        assert!(engine.ruler_active());
        click_more_item(&mut engine, SelectionAction::ToggleEyedropper);
        assert!(engine.eyedropper_active());
        assert!(!engine.ruler_active());
        click_more_item(&mut engine, SelectionAction::ToggleEyedropper);
        assert!(!engine.eyedropper_active());

        assert_eq!(engine.color_format(), ColorFormat::Hex);
        click_more_item(&mut engine, SelectionAction::CycleColorFormat);
        assert_eq!(engine.color_format(), ColorFormat::Rgb);

        click_more_item(&mut engine, SelectionAction::HistoryPrev);
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 200, y: 120, width: 300, height: 200 })
        );
        click_more_item(&mut engine, SelectionAction::HistoryPrev);
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 20, y: 20, width: 120, height: 90 })
        );
        click_more_item(&mut engine, SelectionAction::HistoryNext);
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect { x: 200, y: 120, width: 300, height: 200 })
        );

        // R6: 独立屏幕取色模式（start_eyedropper = true）启动即处于取色态，
        // 左键点击即发出 CopyColor，首次按 Esc 直接退出取色浮层而非落入选区 Idle。
        let mut picker = SelectionEngine::new(
            400,
            300,
            FeatureFlags {
                start_eyedropper: true,
                ..FeatureFlags::default()
            },
        );
        assert!(picker.eyedropper_active());
        picker.handle_event(InputEvent::PointerMove { x: 120, y: 90 });
        let click_outcome = picker.handle_event(InputEvent::LeftDown { x: 120, y: 90 });
        assert_eq!(click_outcome, EngineOutcome::Action(SelectionAction::CopyColor));
        let esc_outcome = picker.handle_event(InputEvent::Key {
            key: LogicalKey::Escape,
            shift: false,
        });
        assert_eq!(esc_outcome, EngineOutcome::Action(SelectionAction::Cancel));

        // 对比：普通区域选区中通过 D 键进入取色态时，首次按 Esc 仅退出取色态回到选区。
        let mut normal = SelectionEngine::new(400, 300, FeatureFlags::default());
        assert!(!normal.eyedropper_active());
        normal.handle_event(InputEvent::Key {
            key: LogicalKey::ToggleEyedropper,
            shift: false,
        });
        assert!(normal.eyedropper_active());
        let normal_esc = normal.handle_event(InputEvent::Key {
            key: LogicalKey::Escape,
            shift: false,
        });
        assert_eq!(normal_esc, EngineOutcome::Redraw);
        assert!(!normal.eyedropper_active());

        // 关闭非基础工具开关（贴图、标尺、取色、色值格式、历史选区、取字、二维码、快存）后，
        // 工具栏与更多菜单不再暴露它们且快捷键被门控，但基础项（复制、保存、取消、撤销/重做/删除）仍保留。
        let mut minimal = SelectionEngine::new(
            1200,
            800,
            FeatureFlags {
                pin_entry: false,
                ocr_entry: false,
                qr_entry: false,
                toolbar_quick_save: false,
                ruler_entry: false,
                eyedropper_entry: false,
                color_format_entry: false,
                selection_history_entry: false,
                ..FeatureFlags::default()
            },
        );
        minimal.seed_cursor(10, 10);
        minimal.handle_event(InputEvent::Key {
            key: LogicalKey::CycleColorFormat,
            shift: false,
        });
        assert_eq!(minimal.color_format(), ColorFormat::Hex);
        minimal.handle_event(InputEvent::Key {
            key: LogicalKey::Tab,
            shift: false,
        });
        assert_eq!(minimal.color_format(), ColorFormat::Hex);
        drag(&mut minimal, (40, 40), (340, 240));
        let minimal_tb = minimal.unified_toolbar().expect("minimal toolbar");
        let all_actions: Vec<SelectionAction> = minimal_tb
            .buttons
            .iter()
            .map(|(a, _)| *a)
            .chain(minimal_tb.menu.iter().copied())
            .collect();
        for hidden in [
            SelectionAction::Pin,
            SelectionAction::QuickSave,
            SelectionAction::Ocr,
            SelectionAction::Qr,
            SelectionAction::ToggleRuler,
            SelectionAction::ToggleEyedropper,
            SelectionAction::CycleColorFormat,
            SelectionAction::HistoryPrev,
            SelectionAction::HistoryNext,
        ] {
            assert!(
                !all_actions.contains(&hidden),
                "disabled action {:?} should not appear in toolbar or menu",
                hidden
            );
        }
        for basic in [
            SelectionAction::Copy,
            SelectionAction::Save,
            SelectionAction::Cancel,
            SelectionAction::Undo,
            SelectionAction::Redo,
            SelectionAction::Delete,
        ] {
            assert!(
                all_actions.contains(&basic),
                "basic action {:?} must remain available",
                basic
            );
        }
        let sel_before = minimal.selection();
        minimal.handle_event(InputEvent::Key {
            key: LogicalKey::ToggleRuler,
            shift: false,
        });
        assert!(!minimal.ruler_active());
        minimal.handle_event(InputEvent::Key {
            key: LogicalKey::ToggleEyedropper,
            shift: false,
        });
        assert!(!minimal.eyedropper_active());
        minimal.handle_event(InputEvent::Key {
            key: LogicalKey::HistoryPrev,
            shift: false,
        });
        assert_eq!(minimal.selection(), sel_before);
        minimal.handle_event(InputEvent::Key {
            key: LogicalKey::HistoryNext,
            shift: false,
        });
        assert_eq!(minimal.selection(), sel_before);
    }
}
