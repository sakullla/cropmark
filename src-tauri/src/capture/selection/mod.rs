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

use crate::annotate::{Annotation, Point, DEFAULT_COLOR};
use crate::capture::geometry::{project_logical_rect_to_frame, MonitorGeom, PhysicalRect};
use crate::capture::snap::{
    SnapCapability, SnapContext, SnapKind, SnapRequest, SnapResult, SnapStack, SnapStep,
};
use crate::capture::windows_list::ListedWindow;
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
        crate::annotate::parse_hex_color(&self.color).unwrap_or(crate::annotate::raster::STROKE)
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
    pub record_format: Option<crate::record::RecordFormat>,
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
            tools: ToolToggles::default(),
            record_even: false,
            record_fps: 0,
            confirm_delay_ms: 0,
            record_format: None,
            recording_entry: false,
            workspace_bar: false,
            allow_window_switch: true,
            window_shadow: true,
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
            magnifier_zoom: crate::annotate::DEFAULT_MAGNIFIER_ZOOM,
            spotlight_dim: crate::annotate::DEFAULT_SPOTLIGHT_DIM,
            sticker_id: crate::annotate::stickers::STICKERS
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
            eyedropper_active: false,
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
        provider: &'static dyn crate::capture::snap::SnapProvider,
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
                        || (action == SelectionAction::Annotate
                            && self.hit_menu(x, y) == Some(action));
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
            EngineState::Selected => {
                self.menu_anchor = self.cursor;
                self.menu_scroll = 0;
                self.state = EngineState::Menu;
                EngineOutcome::Redraw
            }
            EngineState::Menu => {
                // 右键再次点击关闭菜单;取消语义只属于 Esc/菜单项。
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
                if self.magnifier_visible() {
                    self.color_format = self.color_format.next();
                }
                EngineOutcome::Redraw
            }
            LogicalKey::Tab => {
                if self.state == EngineState::Idle
                    && self.selection.is_none()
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
                self.ruler_active = !self.ruler_active;
                if self.ruler_active {
                    self.eyedropper_active = false;
                    self.more_open = false;
                } else {
                    self.ruler_line = None;
                    self.ruler_dragging = false;
                }
                EngineOutcome::Redraw
            }
            LogicalKey::ToggleEyedropper => {
                if self.flags.magnifier {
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
                self.step_selection_history(false);
                EngineOutcome::Redraw
            }
            LogicalKey::HistoryNext => {
                self.step_selection_history(true);
                EngineOutcome::Redraw
            }
            // Esc 分层(各层均保留选区与标注):文字编辑 → 独立取色/像素标尺 → 右键菜单 →
            // 「更多」面板 → 工具选中 → 取消截图。
            LogicalKey::Escape => {
                if self.eyedropper_active {
                    self.eyedropper_active = false;
                    EngineOutcome::Redraw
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
                if self.modifiers.ctrl || self.modifiers.alt {
                    self.resize_by_step(dx, dy);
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

    /// Ctrl/Alt + 方向键步进微调选区右/下边界尺寸，钳制在屏幕内且不小于最小选区尺寸。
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
    pub(crate) fn unified_toolbar(&self) -> Option<composer::UnifiedToolbar> {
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
            let Some((fallback, _)) = crate::annotate::stickers::STICKERS.first().copied() else {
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
            let to = Point {
                x: cursor.0 as f64,
                y: cursor.1 as f64,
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
        let x = anchor.0.min(cursor.0) as f64;
        let y = anchor.1.min(cursor.1) as f64;
        let width = (cursor.0 - anchor.0).unsigned_abs() as f64;
        let height = (cursor.1 - anchor.1).unsigned_abs() as f64;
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
        self.notice = Some(crate::i18n::t("record.selection.yielded"));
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
            return Err(crate::i18n::t("error.record.region"));
        };
        match self.planned_recording_rect(rect) {
            Ok(next) => {
                self.selection = Some(next);
                Ok(next)
            }
            Err(message) => {
                if let Some(current) = self.selection {
                    if let Some(format) = self.flags.record_format {
                        let adjusted = crate::record::RecordRegion::new(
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
        let region = crate::record::RecordRegion::new(rect.x, rect.y, rect.width, rect.height);
        match crate::record::native_chrome::plan(region, &monitor) {
            Some(plan) => match plan.capture.for_format(format) {
                Ok(capture) => Ok(PhysicalRect {
                    x: capture.x,
                    y: capture.y,
                    width: capture.width,
                    height: capture.height,
                }),
                Err(error) => Err(error.user_message()),
            },
            None => Err(crate::i18n::t("error.record.region")),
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
                    crate::settings::MIN_NUMBER_START as i32,
                    crate::settings::MAX_NUMBER_START as i32,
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

    /// 按住 Shift 拖选时锁定 1:1 正方形（沿拖动象限伸展并钳制在屏幕内）。
    fn drag_rect_constrained(
        anchor: (i32, i32),
        current: (i32, i32),
        screen: (i32, i32),
        lock_square: bool,
    ) -> PhysicalRect {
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
            | SelectionAction::More => true,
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
            let geom = crate::annotate::bubble_geometry(*x, *y, *width, *height, *tail);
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
            let samples = crate::annotate::sample_arrow_points(*from, *to, *curve_offset, 16);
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::snap::SnapProvider;

    /// 选区几何/交互测试基准:关闭即时标注与光标提示之外无关的开关,
    /// 避免横条覆盖选区内部探针;标注行为由专门测试覆盖。
    fn new_engine() -> SelectionEngine {
        SelectionEngine::new(
            320,
            200,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        )
    }

    fn drag(engine: &mut SelectionEngine, from: (i32, i32), to: (i32, i32)) {
        engine.handle_event(InputEvent::LeftDown {
            x: from.0,
            y: from.1,
        });
        engine.handle_event(InputEvent::PointerMove { x: to.0, y: to.1 });
        engine.handle_event(InputEvent::LeftUp { x: to.0, y: to.1 });
    }

    #[test]
    fn recording_rect_is_even_before_confirm() {
        let mut engine = SelectionEngine::new(
            400,
            300,
            FeatureFlags {
                record_even: true,
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        );
        drag(&mut engine, (10, 12), (110, 62));
        let selection = engine.selection().expect("selection");
        assert_eq!(selection.width % 2, 0);
        assert_eq!(selection.height % 2, 0);
        assert!(selection.width >= MIN_SELECTION_SIZE);
        let label = composer::size_readout(selection);
        assert!(label.starts_with(&format!("{} × {}", selection.width, selection.height)));
        let mut plain = SelectionEngine::new(400, 300, FeatureFlags::default());
        drag(&mut plain, (10, 12), (110, 62));
        let raw = plain.selection().unwrap();
        assert!(selection.width <= raw.width && selection.height <= raw.height);
    }

    #[test]
    fn fullscreen_recording_preserves_full_selection_without_legacy_chrome_shrinking() {
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                inline_annotation: false,
                recording: true,
                recording_entry: true,
                record_format: Some(crate::record::RecordFormat::Mp4),
                record_fps: 30,
                ..FeatureFlags::default()
            },
        );
        drag(&mut engine, (0, 0), (799, 599));
        let selection = engine.selection().expect("选区");
        assert_eq!(
            (selection.width, selection.height),
            (800, 600),
            "整屏录制必须与选区 1:1 对齐，绝不再静默内缩控制条高度"
        );
        assert_eq!(selection.width % 2, 0);
        assert_eq!(selection.height % 2, 0);
    }

    #[test]
    fn region_recording_starts_immediately_without_shrinking_valid_fullscreen_rect() {
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                inline_annotation: false,
                recording: true,
                record_format: Some(crate::record::RecordFormat::Mp4),
                ..FeatureFlags::default()
            },
        );
        drag(&mut engine, (0, 0), (799, 599));
        let seen = engine.selection().expect("选区");
        assert_eq!((seen.width, seen.height), (800, 600));
        let click_recording = |engine: &mut SelectionEngine| {
            engine.handle_event(InputEvent::RightDown { x: 100, y: 100 });
            let items = engine.current_menu_items();
            let panel = composer::menu_panel(
                engine.metrics(),
                engine.menu_anchor(),
                engine.size(),
                &items,
            );
            let (_, rect) = composer::menu_item_rects(engine.metrics(), panel, &items)
                .into_iter()
                .find(|(action, _)| *action == SelectionAction::Recording)
                .expect("录屏菜单项");
            let (x, y) = rect.center();
            engine.handle_event(InputEvent::LeftDown { x, y });
            engine.handle_event(InputEvent::LeftUp { x, y })
        };
        assert_eq!(
            click_recording(&mut engine),
            EngineOutcome::Action(SelectionAction::Recording)
        );
        assert_eq!(
            engine.selection(),
            Some(seen),
            "录屏启动后选区尺寸保持原样不被静默内缩"
        );
    }

    #[test]
    fn overflow_menu_hit_matches_the_toolbar_menu() {
        let mut engine = inline_engine(180, 700);
        drag_selection(&mut engine, (8, 40), (70, 110));
        let toolbar = engine.unified_toolbar().expect("toolbar");
        let pinned = composer::menu_items(engine.flags());
        engine.handle_event(InputEvent::RightDown { x: 40, y: 70 });
        let items = engine.current_menu_items();
        assert_eq!(items, toolbar.menu, "命中列表必须与横条 menu 相同");
        let overflow = items
            .iter()
            .copied()
            .find(|action| matches!(action, SelectionAction::Tool(_)))
            .expect("窄屏菜单应含溢出的绘制工具");
        assert!(!pinned.contains(&overflow));
        let metrics = engine.metrics();
        let panel = composer::menu_panel(metrics, engine.menu_anchor(), engine.size(), &items);
        let (action, rect) = composer::menu_item_rects(metrics, panel, &items)
            .into_iter()
            .find(|(action, _)| *action == overflow)
            .expect("溢出工具有命中矩形");
        let (cx, cy) = rect.center();
        assert_eq!(engine.hit_menu(cx, cy), Some(action));
        assert_eq!(
            composer::action_label(action),
            composer::action_label(overflow)
        );
    }

    #[test]
    fn rejected_recording_region_stays_on_the_adjusted_selection() {
        let mut engine = SelectionEngine::new(
            4000,
            80,
            FeatureFlags {
                inline_annotation: false,
                recording: true,
                recording_entry: true,
                record_format: Some(crate::record::RecordFormat::Mp4),
                ..FeatureFlags::default()
            },
        );
        drag(&mut engine, (0, 10), (3999, 70));
        let before = engine.selection().expect("selection");
        assert!(before.width > 3840, "用例必须超出 MP4 长边");
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.state(), &EngineState::Selected);
        let stayed = engine.selection().expect("调整后的选区还在");
        assert_eq!(stayed.width % 2, 0);
        assert_eq!(stayed.height % 2, 0);
        assert!(stayed.width <= before.width && stayed.height <= before.height);
        let notice = engine.take_notice().expect("应说明放不下的原因");
        assert!(!notice.is_empty());
        assert!(engine.take_notice().is_none());

        // 普通区域里的 Enter 仍是截图,不因录屏格式校验收起选区。
        let mut region = SelectionEngine::new(
            4000,
            80,
            FeatureFlags {
                inline_annotation: false,
                recording: true,
                record_format: Some(crate::record::RecordFormat::Mp4),
                ..FeatureFlags::default()
            },
        );
        drag(&mut region, (0, 10), (3999, 70));
        assert!(matches!(
            region.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false,
            }),
            EngineOutcome::Confirmed(_)
        ));
    }

    #[test]
    fn drag_creates_selection_and_enter_confirms_it() {
        let mut engine = new_engine();
        engine.handle_event(InputEvent::LeftDown { x: 10, y: 10 });
        engine.handle_event(InputEvent::PointerMove { x: 110, y: 60 });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 10,
                y: 10,
                width: 101,
                height: 51
            })
        );
        assert_eq!(
            engine.state(),
            &EngineState::Dragging {
                anchor_x: 10,
                anchor_y: 10
            }
        );
        engine.handle_event(InputEvent::LeftUp { x: 110, y: 60 });
        assert_eq!(engine.state(), &EngineState::Selected);
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false
            }),
            EngineOutcome::Confirmed(PhysicalRect {
                x: 10,
                y: 10,
                width: 101,
                height: 51
            })
        );
    }

    #[test]
    fn tiny_drag_is_discarded_on_release() {
        let mut engine = new_engine();
        drag(&mut engine, (10, 10), (11, 10));
        assert_eq!(engine.selection(), None);
        assert_eq!(engine.state(), &EngineState::Idle);
        // 无选区时 Enter 不产出确认,横条也不可见(<2px 可重拖)。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        assert!(!engine.scene().toolbar_visible);
    }

    /// R7 测试 provider:命中栈固定为 控件(20,20,40×30) → 窗口(0,0,320×200),
    /// 点必须落在画布内(10,10)-(310,190)。
    #[derive(Debug)]
    struct TestSnapProvider;

    impl crate::capture::snap::SnapProvider for TestSnapProvider {
        fn capability(&self) -> SnapCapability {
            SnapCapability::Full
        }

        fn hit(&self, _context: SnapContext, x: i32, y: i32) -> SnapStack {
            use crate::capture::snap::{SnapHit, SnapKind, SnapRect};
            if (10..=310).contains(&x) && (10..=190).contains(&y) {
                SnapStack::new(vec![
                    SnapHit {
                        kind: SnapKind::Control,
                        rect: SnapRect::new(20, 20, 40, 30),
                        label: Some("ok-button".into()),
                    },
                    SnapHit {
                        kind: SnapKind::Window,
                        rect: SnapRect::new(0, 0, 320, 200),
                        label: Some("Notes".into()),
                    },
                ])
            } else {
                SnapStack::empty()
            }
        }
    }

    static TEST_SNAP: TestSnapProvider = TestSnapProvider;

    #[derive(Debug)]
    struct UnavailableSnapProvider;

    impl crate::capture::snap::SnapProvider for UnavailableSnapProvider {
        fn capability(&self) -> SnapCapability {
            SnapCapability::Unavailable {
                reason_key: "error.capture.snap_unavailable",
            }
        }

        fn hit(&self, _context: SnapContext, _x: i32, _y: i32) -> SnapStack {
            SnapStack::empty()
        }
    }

    static UNAVAILABLE_SNAP: UnavailableSnapProvider = UnavailableSnapProvider;

    fn snap_context() -> SnapContext {
        SnapContext::new((0, 0), (0, 0), 1.0)
    }

    fn snap_engine() -> SelectionEngine {
        new_engine().with_snap(&TEST_SNAP, snap_context())
    }

    fn snap_worker(engine: &SelectionEngine) -> SnapWorker {
        SnapWorker::spawn(crate::capture::snap::FrameSnap::new(
            &TEST_SNAP,
            snap_context(),
            engine.size(),
        ))
    }

    fn settle_snap(engine: &mut SelectionEngine, worker: &SnapWorker) {
        let Some(request) = engine.take_snap_request() else {
            return;
        };
        worker.submit(request);
        let result = worker
            .poll_timeout(std::time::Duration::from_secs(2))
            .expect("snap worker result");
        engine.apply_snap_result(result);
    }

    #[test]
    fn hover_highlights_deepest_hit_and_click_adopts_the_highlight() {
        let mut engine = snap_engine();
        let worker = snap_worker(&engine);
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        assert!(
            engine.snap_highlight().is_none(),
            "PointerMove must not hit on the caller before the worker result is applied"
        );
        settle_snap(&mut engine, &worker);
        // 默认高亮最深控件(悬停按钮即高亮按钮边界),尺寸显示随高亮更新
        // 由场景携带的同一矩形驱动。
        let expected = PhysicalRect {
            x: 20,
            y: 20,
            width: 40,
            height: 30,
        };
        assert_eq!(engine.snap_highlight(), Some(expected));
        assert_eq!(engine.scene().snap_highlight, Some(expected));
        assert_eq!(engine.snap_capability(), Some(SnapCapability::Full));

        // 点击(按下/松开无拖动)确认当前高亮区域为选区。点落在控件矩形内。
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        assert_eq!(
            engine.state(),
            &EngineState::Dragging {
                anchor_x: 50,
                anchor_y: 40
            }
        );
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 50, y: 40 }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.selection(), Some(expected));
        assert_eq!(engine.state(), &EngineState::Selected);
        assert_eq!(engine.snap_highlight(), None);

        // 像素微调仍作用于采纳后的选区。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::ArrowRight,
            shift: false,
        });
        assert_eq!(engine.selection().unwrap().x, 21);
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false,
            }),
            EngineOutcome::Confirmed(PhysicalRect {
                x: 21,
                y: 20,
                width: 40,
                height: 30,
            })
        );
    }

    #[test]
    fn wheel_switches_parent_child_levels_and_clamps_at_ends() {
        let mut engine = snap_engine();
        let worker = snap_worker(&engine);
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 50 });
        settle_snap(&mut engine, &worker);
        assert_eq!(engine.snap_stack().len(), 2);
        let control = PhysicalRect {
            x: 20,
            y: 20,
            width: 40,
            height: 30,
        };
        let window = PhysicalRect {
            x: 0,
            y: 0,
            width: 320,
            height: 200,
        };
        // 向上滚 = 父级方向(顶层窗口),到顶后钳制。
        assert_eq!(
            engine.handle_event(InputEvent::Wheel { delta: 1 }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.snap_highlight(), Some(window));
        engine.handle_event(InputEvent::Wheel { delta: 1 });
        assert_eq!(engine.snap_highlight(), Some(window));
        // 向下滚 = 子级方向(更深控件),到底后钳制。
        engine.handle_event(InputEvent::Wheel { delta: -1 });
        assert_eq!(engine.snap_highlight(), Some(control));
        engine.handle_event(InputEvent::Wheel { delta: -1 });
        assert_eq!(engine.snap_highlight(), Some(control));
    }

    #[test]
    fn click_jitter_within_threshold_still_adopts_the_highlight() {
        let control = PhysicalRect {
            x: 20,
            y: 20,
            width: 40,
            height: 30,
        };
        // 1–2px 手抖(含对角)不改变点击语义:松开仍采纳高亮控件。
        let mut engine = snap_engine();
        let worker = snap_worker(&engine);
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        settle_snap(&mut engine, &worker);
        assert_eq!(engine.snap_highlight(), Some(control));
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        engine.handle_event(InputEvent::PointerMove { x: 51, y: 42 });
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 51, y: 42 }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.selection(), Some(control));
        assert_eq!(engine.state(), &EngineState::Selected);

        // 阈值边界(任一分量 = 3px)仍按点击处理,与 Web 覆盖层 ">3" 判定一致。
        let mut engine = snap_engine();
        let worker = snap_worker(&engine);
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        settle_snap(&mut engine, &worker);
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        engine.handle_event(InputEvent::PointerMove { x: 53, y: 37 });
        engine.handle_event(InputEvent::LeftUp { x: 53, y: 37 });
        assert_eq!(engine.selection(), Some(control));
        assert_eq!(engine.state(), &EngineState::Selected);
    }

    #[test]
    fn drag_beyond_threshold_becomes_free_selection_without_snap_fallback() {
        // 超过阈值(4px)即放弃点击吸附;拖动越过阈值后回到阈值内也不回退,
        // 自由框选始终自按下点起算。
        let mut engine = snap_engine();
        let worker = snap_worker(&engine);
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        settle_snap(&mut engine, &worker);
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        engine.handle_event(InputEvent::PointerMove { x: 54, y: 40 });
        engine.handle_event(InputEvent::PointerMove { x: 51, y: 41 });
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 51, y: 41 }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 50,
                y: 40,
                width: 2,
                height: 2,
            })
        );
        assert_eq!(engine.state(), &EngineState::Selected);
    }

    #[test]
    fn dragging_away_from_a_highlight_keeps_free_selection() {
        let mut engine = snap_engine();
        let worker = snap_worker(&engine);
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        settle_snap(&mut engine, &worker);
        assert!(engine.snap_highlight().is_some());
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        engine.handle_event(InputEvent::PointerMove { x: 200, y: 120 });
        engine.handle_event(InputEvent::LeftUp { x: 200, y: 120 });
        // 拖动覆盖点击确认:得到自由框选矩形而不是命中高亮。
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 50,
                y: 40,
                width: 151,
                height: 81,
            })
        );
        assert_eq!(engine.snap_highlight(), None);
    }

    #[test]
    fn unavailable_detection_falls_back_to_free_selection_with_capability_reason() {
        let mut engine =
            new_engine().with_snap(&UNAVAILABLE_SNAP, SnapContext::new((0, 0), (0, 0), 1.0));
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 50 });
        assert_eq!(engine.snap_highlight(), None);
        assert_eq!(
            engine.snap_capability(),
            Some(SnapCapability::Unavailable {
                reason_key: "error.capture.snap_unavailable",
            })
        );
        // 检测不可用时滚轮不产生高亮,自由框选照常工作。
        assert_eq!(
            engine.handle_event(InputEvent::Wheel { delta: 1 }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.snap_highlight(), None);
        drag(&mut engine, (40, 30), (200, 120));
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 40,
                y: 30,
                width: 161,
                height: 91,
            })
        );
    }

    #[test]
    fn wheel_without_highlight_is_ignored() {
        let mut engine = snap_engine();
        // 光标在无命中区域:滚轮不产生高亮,也不改变选择状态。
        let worker = snap_worker(&engine);
        engine.handle_event(InputEvent::PointerMove { x: 2, y: 2 });
        settle_snap(&mut engine, &worker);
        assert_eq!(engine.snap_highlight(), None);
        assert_eq!(
            engine.handle_event(InputEvent::Wheel { delta: 1 }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.snap_highlight(), None);
        assert_eq!(engine.selection(), None);
    }

    #[test]
    fn pointer_moves_keep_only_the_latest_snap_request() {
        let mut engine = snap_engine();
        engine.handle_event(InputEvent::PointerMove { x: 20, y: 20 });
        engine.handle_event(InputEvent::PointerMove { x: 40, y: 30 });
        engine.handle_event(InputEvent::PointerMove { x: 55, y: 40 });
        let request = engine.take_snap_request().expect("latest request");
        assert!(engine.take_snap_request().is_none());
        assert_eq!(request.cursor, (55, 40));
        assert_eq!(request.generation, 3);
        assert!(engine.snap_highlight().is_none());
    }

    #[test]
    fn leaving_highlight_clears_immediately_and_stale_results_are_dropped() {
        let mut engine = snap_engine();
        let worker = snap_worker(&engine);
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        let first = engine.take_snap_request().expect("first request");
        worker.submit(first);
        let first_result = worker
            .poll_timeout(std::time::Duration::from_secs(2))
            .expect("first result");
        assert!(engine.apply_snap_result(first_result.clone()));
        let control = engine.snap_highlight().expect("control highlight");

        // 仍在当前高亮内:先留着旧矩形,同时记下新请求。
        engine.handle_event(InputEvent::PointerMove { x: 30, y: 30 });
        assert_eq!(engine.snap_highlight(), Some(control));
        let inside = engine.take_snap_request().expect("inside request");
        assert_ne!(inside.generation, first.generation);

        // 指针离开高亮矩形后立刻清空,不等 worker。
        engine.handle_event(InputEvent::PointerMove { x: 70, y: 40 });
        assert!(engine.snap_highlight().is_none());
        let outside = engine.take_snap_request().expect("outside request");

        assert!(!engine.apply_snap_result(first_result.clone()));
        assert!(engine.snap_highlight().is_none());
        assert!(!engine.apply_snap_result(SnapResult {
            generation: inside.generation,
            cursor: inside.cursor,
            stack: first_result.stack.clone(),
        }));
        assert!(engine.snap_highlight().is_none());
        assert!(engine.apply_snap_result(SnapResult {
            generation: outside.generation,
            cursor: outside.cursor,
            stack: first_result.stack,
        }));
        assert!(engine.snap_highlight().is_some());
    }

    #[test]
    fn result_arriving_while_pressed_is_kept_for_the_next_click() {
        let mut engine = snap_engine();
        let worker = snap_worker(&engine);
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        let request = engine.take_snap_request().expect("hover request");
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        worker.submit(request);
        let result = worker
            .poll_timeout(std::time::Duration::from_secs(2))
            .expect("worker result");
        assert_eq!(result.cursor, (50, 40));
        assert!(
            !engine.apply_snap_result(result),
            "a press still in progress must not publish the highlight"
        );
        assert!(engine.snap_highlight().is_none());
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 50, y: 40 }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.selection(), None);
        assert_eq!(engine.state(), &EngineState::Idle);
        let expected = PhysicalRect {
            x: 20,
            y: 20,
            width: 40,
            height: 30,
        };
        assert_eq!(engine.snap_highlight(), Some(expected));
        assert!(
            engine.take_snap_request().is_none(),
            "the same cursor must not be queried again"
        );

        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        engine.handle_event(InputEvent::LeftUp { x: 50, y: 40 });
        assert_eq!(engine.selection(), Some(expected));
        assert_eq!(engine.state(), &EngineState::Selected);
        assert!(engine.snap_highlight().is_none());
    }

    #[test]
    fn gesture_that_moves_and_forms_no_selection_requeues_snap() {
        let mut engine = snap_engine();
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        let first = engine.take_snap_request().expect("hover request");
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        engine.handle_event(InputEvent::PointerMove { x: 80, y: 70 });
        let stale = SnapResult {
            generation: first.generation,
            cursor: first.cursor,
            stack: TEST_SNAP.hit(snap_context(), 50, 40),
        };
        assert!(!engine.apply_snap_result(stale.clone()));
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        engine.handle_event(InputEvent::LeftUp { x: 50, y: 40 });
        assert_eq!(engine.selection(), None);
        assert_eq!(engine.state(), &EngineState::Idle);
        assert!(engine.snap_highlight().is_none());
        assert!(!engine.apply_snap_result(stale));
        let again = engine
            .take_snap_request()
            .expect("gesture moved, so the same cursor is queried again");
        assert_eq!(again.cursor, (50, 40));
        assert!(again.generation > first.generation);
        assert!(engine.apply_snap_result(SnapResult {
            generation: again.generation,
            cursor: again.cursor,
            stack: TEST_SNAP.hit(snap_context(), 50, 40),
        }));
        assert!(engine.snap_highlight().is_some());
    }

    #[test]
    fn confirmed_selection_drops_a_held_snap_result() {
        let mut engine = snap_engine();
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        let request = engine.take_snap_request().expect("hover request");
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        assert!(!engine.apply_snap_result(SnapResult {
            generation: request.generation,
            cursor: request.cursor,
            stack: TEST_SNAP.hit(snap_context(), 50, 40),
        }));
        engine.handle_event(InputEvent::PointerMove { x: 90, y: 80 });
        engine.handle_event(InputEvent::LeftUp { x: 90, y: 80 });
        assert_eq!(engine.state(), &EngineState::Selected);
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 50,
                y: 40,
                width: 41,
                height: 41,
            })
        );
        assert!(engine.snap_highlight().is_none());
        assert!(engine.take_snap_request().is_none());
        assert!(!engine.apply_snap_result(SnapResult {
            generation: request.generation,
            cursor: request.cursor,
            stack: TEST_SNAP.hit(snap_context(), 50, 40),
        }));
        assert_eq!(engine.state(), &EngineState::Selected);
        assert!(engine.snap_highlight().is_none());
    }

    #[test]
    fn keyboard_nudge_steps_one_and_ten_and_clamps_to_screen() {
        let mut engine = SelectionEngine::new(200, 150, FeatureFlags::default());
        drag(&mut engine, (100, 50), (180, 120)); // 81×71
        let nudge = |engine: &mut SelectionEngine, key: LogicalKey, shift: bool| {
            engine.handle_event(InputEvent::Key { key, shift })
        };
        nudge(&mut engine, LogicalKey::ArrowRight, true);
        assert_eq!(engine.selection().unwrap().x, 110);
        // 110+81+10=201 超出 200,第二步即钳制到 119,第三步保持 119。
        nudge(&mut engine, LogicalKey::ArrowRight, true);
        assert_eq!(engine.selection().unwrap().x, 119);
        nudge(&mut engine, LogicalKey::ArrowRight, true);
        assert_eq!(engine.selection().unwrap().x, 119);
        nudge(&mut engine, LogicalKey::ArrowLeft, false);
        assert_eq!(engine.selection().unwrap().x, 118);
        // 上边界钳制到 0。
        for _ in 0..60 {
            nudge(&mut engine, LogicalKey::ArrowUp, true);
        }
        assert_eq!(engine.selection().unwrap().y, 0);
        // 尺寸不变。
        let sel = engine.selection().unwrap();
        assert_eq!((sel.width, sel.height), (81, 71));
    }

    #[test]
    fn arrows_without_selection_are_noop() {
        let mut engine = new_engine();
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::ArrowLeft,
                shift: true
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.selection(), None);
    }

    #[test]
    fn escape_cancels_from_dragging_and_layers_menu_before_cancel() {
        let mut engine = new_engine();
        engine.handle_event(InputEvent::LeftDown { x: 10, y: 10 });
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false
            }),
            EngineOutcome::Cancelled
        );
        let mut engine = new_engine();
        drag(&mut engine, (20, 20), (100, 80));
        let expected_sel = engine.selection();
        engine.handle_event(InputEvent::RightDown { x: 60, y: 50 });
        assert_eq!(engine.state(), &EngineState::Menu);
        // R2: 菜单打开时第一次 Esc 先关闭菜单并保留选区。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.state(), &EngineState::Selected);
        assert_eq!(engine.selection(), expected_sel);
        // 第二次 Esc 才退出截图会话。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false
            }),
            EngineOutcome::Cancelled
        );
    }

    #[test]
    fn handle_adjust_enforces_minimum_size_and_screen_clamp() {
        let mut engine = new_engine();
        drag(&mut engine, (20, 20), (100, 80)); // (20,20)-(100,80)
        assert_eq!(
            engine.handle_event(InputEvent::LeftDown { x: 20, y: 20 }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            engine.state(),
            &EngineState::Adjusting {
                handle: HandleKind::NorthWest
            }
        );
        // 把 NW 拖过 SE 角:钳制为最小尺寸。
        engine.handle_event(InputEvent::PointerMove { x: 150, y: 150 });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 99,
                y: 79,
                width: 2,
                height: 2
            })
        );
        engine.handle_event(InputEvent::LeftUp { x: 150, y: 150 });
        assert_eq!(engine.state(), &EngineState::Selected);
    }

    #[test]
    fn dragging_interior_moves_selection_and_clamps_inside_screen() {
        let mut engine = new_engine();
        drag(&mut engine, (20, 20), (100, 80)); // 81×61 at (20,20)
        engine.handle_event(InputEvent::LeftDown { x: 60, y: 50 });
        assert!(matches!(engine.state(), EngineState::Moving { .. }));
        engine.handle_event(InputEvent::PointerMove { x: 300, y: -50 });
        let sel = engine.selection().unwrap();
        assert_eq!((sel.width, sel.height), (81, 61));
        assert_eq!(sel.x, 320 - 81);
        assert_eq!(sel.y, 0);
        engine.handle_event(InputEvent::LeftUp { x: 300, y: -50 });
        assert_eq!(engine.state(), &EngineState::Selected);
    }

    #[test]
    fn moving_selection_tracks_cursor_one_to_one_across_multiple_moves() {
        let mut engine = new_engine();
        drag(&mut engine, (20, 20), (100, 80)); // 81×61 at (20,20)
        engine.handle_event(InputEvent::LeftDown { x: 60, y: 50 });
        engine.handle_event(InputEvent::PointerMove { x: 70, y: 55 });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 30,
                y: 25,
                width: 81,
                height: 61
            })
        );
        engine.handle_event(InputEvent::PointerMove { x: 80, y: 60 });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 40,
                y: 30,
                width: 81,
                height: 61
            })
        );
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 10,
                y: 10,
                width: 81,
                height: 61
            })
        );
    }

    #[test]
    fn left_down_outside_selection_starts_a_new_drag() {
        let mut engine = new_engine();
        drag(&mut engine, (20, 20), (100, 80));
        engine.handle_event(InputEvent::LeftDown { x: 250, y: 180 });
        assert!(matches!(engine.state(), EngineState::Dragging { .. }));
        assert_eq!(engine.selection(), None);
    }

    #[test]
    fn toolbar_press_emits_matching_action() {
        let mut engine = SelectionEngine::new(
            900,
            400,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        );
        drag(&mut engine, (40, 30), (200, 120));
        let toolbar = engine.unified_toolbar().expect("toolbar");
        assert!(!toolbar.buttons.is_empty());
        // 选保存按钮(非末项取消/更多,取消走 Cancelled)。
        let (expected, rect) = toolbar
            .buttons
            .iter()
            .find(|(action, _)| *action == SelectionAction::Save)
            .copied()
            .unwrap();
        let (cx, cy) = rect.center();
        assert_eq!(
            engine.handle_event(InputEvent::LeftDown { x: cx, y: cy }),
            EngineOutcome::Redraw
        );
        assert!(matches!(
            engine.state(),
            EngineState::PressingChrome { action } if *action == expected
        ));
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: cx, y: cy }),
            EngineOutcome::Action(expected)
        );
        // 关闭复制开关后,动作集与命中都不再出现复制(首位动作变为保存)。
        let off = FeatureFlags {
            inline_annotation: false,
            toolbar_copy: false,
            ..FeatureFlags::default()
        };
        let mut restricted = SelectionEngine::new(320, 200, off);
        drag(&mut restricted, (40, 30), (200, 120));
        let buttons = composer::toolbar_buttons(off, false);
        assert!(!buttons.contains(&SelectionAction::Copy));
        let toolbar = restricted.unified_toolbar().expect("toolbar");
        let (_, first) = toolbar.buttons.first().copied().unwrap();
        let (fx, fy) = first.center();
        assert_eq!(
            restricted.hit_toolbar(fx, fy),
            Some(SelectionAction::Annotate)
        );
        // 保存仍在且可命中。
        let (_, save_rect) = toolbar
            .buttons
            .iter()
            .find(|(action, _)| *action == SelectionAction::Save)
            .copied()
            .unwrap();
        let (sx, sy) = save_rect.center();
        assert_eq!(restricted.hit_toolbar(sx, sy), Some(SelectionAction::Save));
    }

    #[test]
    fn menu_actions_confirm_and_cancel_correctly() {
        // 7 项菜单(含二维码)需要足够的竖直空间才能完整落在画面内;
        // 小画布上菜单会按屏内钳制,取消项可能落在夹取范围之外。
        let mut engine = SelectionEngine::new(
            320,
            400,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        );
        drag(&mut engine, (40, 30), (200, 120));
        engine.handle_event(InputEvent::PointerMove { x: 150, y: 100 });
        assert_eq!(
            engine.handle_event(InputEvent::RightDown { x: 150, y: 100 }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.state(), &EngineState::Menu);
        assert_eq!(engine.menu_anchor(), (150, 100));
        let items = engine.current_menu_items();
        let panel = composer::menu_panel(
            engine.metrics(),
            engine.menu_anchor(),
            engine.size(),
            &items,
        );
        let rects = composer::menu_item_rects(engine.metrics(), panel, &items);
        // 点击"取字"。
        let ocr = rects
            .iter()
            .find(|(action, _)| *action == SelectionAction::Ocr)
            .copied()
            .unwrap();
        let mut with_menu = engine.clone();
        let (cx, cy) = ocr.1.center();
        assert_eq!(
            with_menu.handle_event(InputEvent::LeftDown { x: cx, y: cy }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            with_menu.handle_event(InputEvent::LeftUp { x: cx, y: cy }),
            EngineOutcome::Action(SelectionAction::Ocr)
        );
        // R2: 菜单打开时第一次 Esc 先关闭菜单并保留选区，第二次 Esc 才结束会话。
        let mut cancelling = engine.clone();
        assert_eq!(
            cancelling.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(cancelling.state(), &EngineState::Selected);
        assert!(cancelling.selection().is_some());
        assert_eq!(
            cancelling.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Cancelled
        );
        // 菜单外点击关闭菜单并保留选区。
        let mut closing = engine;
        assert_eq!(
            closing.handle_event(InputEvent::LeftDown { x: 5, y: 5 }),
            EngineOutcome::Redraw
        );
        assert_eq!(closing.state(), &EngineState::Selected);
        assert!(closing.selection().is_some());
    }

    #[test]
    fn toolbar_press_aborted_if_released_off_button() {
        let mut engine = new_engine();
        drag(&mut engine, (40, 30), (200, 120));
        let toolbar = engine.unified_toolbar().expect("toolbar");
        let (expected, rect) = toolbar.buttons.first().copied().unwrap();
        let (cx, cy) = rect.center();
        assert_eq!(
            engine.handle_event(InputEvent::LeftDown { x: cx, y: cy }),
            EngineOutcome::Redraw
        );
        assert!(matches!(
            engine.state(),
            EngineState::PressingChrome { action } if *action == expected
        ));
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 5, y: 5 }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.state(), &EngineState::Selected);
        assert!(engine.selection().is_some());
    }

    #[test]
    fn copy_color_key_requires_magnifier_flag() {
        let mut engine = new_engine();
        engine.handle_event(InputEvent::PointerMove { x: 100, y: 100 });
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyColor,
                shift: false
            }),
            EngineOutcome::Action(SelectionAction::CopyColor)
        );
        let mut off = new_engine();
        off.flags.magnifier = false;
        assert_eq!(
            off.handle_event(InputEvent::Key {
                key: LogicalKey::CopyColor,
                shift: false
            }),
            EngineOutcome::Redraw
        );
    }

    #[test]
    fn edge_drag_resizes_along_single_axis_and_clamps() {
        let mut engine = new_engine();
        drag(&mut engine, (40, 30), (200, 120)); // (40,30)-(200,120)
                                                 // 拖右边线(±6px 带内、手柄半径外):只改宽度。
        assert_eq!(
            engine.handle_event(InputEvent::LeftDown { x: 203, y: 100 }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            engine.state(),
            &EngineState::AdjustingEdge {
                edge: EdgeKind::East
            }
        );
        engine.handle_event(InputEvent::PointerMove { x: 260, y: 100 });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 40,
                y: 30,
                width: 221,
                height: 91
            })
        );
        engine.handle_event(InputEvent::LeftUp { x: 260, y: 100 });
        assert_eq!(engine.state(), &EngineState::Selected);
        // 拖下边线:只改高度,且钳制到画布底。
        engine.handle_event(InputEvent::LeftDown { x: 100, y: 120 });
        assert_eq!(
            engine.state(),
            &EngineState::AdjustingEdge {
                edge: EdgeKind::South
            }
        );
        engine.handle_event(InputEvent::PointerMove { x: 100, y: 999 });
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 40,
                y: 30,
                width: 221,
                height: 170
            })
        );
        engine.handle_event(InputEvent::LeftUp { x: 100, y: 999 });
        // 拖左边线越过右边:钳制为最小宽度,位置随动。
        engine.handle_event(InputEvent::LeftDown { x: 40, y: 100 });
        assert_eq!(
            engine.state(),
            &EngineState::AdjustingEdge {
                edge: EdgeKind::West
            }
        );
        engine.handle_event(InputEvent::PointerMove { x: 400, y: 100 });
        let sel = engine.selection().unwrap();
        assert_eq!((sel.x, sel.width), (259, 2));
        engine.handle_event(InputEvent::LeftUp { x: 400, y: 100 });
        assert_eq!(engine.state(), &EngineState::Selected);
    }

    #[test]
    fn cursor_hint_maps_handles_edges_interior_and_outside() {
        // 关闭放大镜与即时标注:本测试只核对选区几何映射(chrome 优先级另有专项测试)。
        let flags = FeatureFlags {
            magnifier: false,
            inline_annotation: false,
            ..FeatureFlags::default()
        };
        let mut engine = SelectionEngine::new(320, 200, flags);
        // 无选区:crosshair。
        assert_eq!(engine.cursor_for(10, 10), CursorHint::Crosshair);
        drag(&mut engine, (40, 30), (200, 120)); // (40,30)-(200,120)
                                                 // 角/边手柄 → 对应斜向/轴向 resize。
        assert_eq!(engine.cursor_for(40, 30), CursorHint::ResizeNWSE);
        assert_eq!(engine.cursor_for(200, 120), CursorHint::ResizeNWSE);
        assert_eq!(engine.cursor_for(200, 30), CursorHint::ResizeNESW);
        assert_eq!(engine.cursor_for(40, 120), CursorHint::ResizeNESW);
        assert_eq!(engine.cursor_for(120, 30), CursorHint::ResizeNS);
        assert_eq!(engine.cursor_for(200, 75), CursorHint::ResizeEW);
        // 边带(手柄半径外、边线 ±6px 内)→ 轴向 resize。
        assert_eq!(engine.cursor_for(160, 34), CursorHint::ResizeNS);
        assert_eq!(engine.cursor_for(44, 100), CursorHint::ResizeEW);
        assert_eq!(engine.cursor_for(160, 116), CursorHint::ResizeNS);
        // 内部 → move;外部 → crosshair。
        assert_eq!(engine.cursor_for(120, 75), CursorHint::Move);
        assert_eq!(engine.cursor_for(10, 10), CursorHint::Crosshair);
        // 拖动手柄/移动期间保持对应提示。
        engine.handle_event(InputEvent::LeftDown { x: 40, y: 30 });
        assert_eq!(engine.cursor_for(100, 100), CursorHint::ResizeNWSE);
        engine.handle_event(InputEvent::LeftUp { x: 40, y: 30 });
        engine.handle_event(InputEvent::LeftDown { x: 120, y: 75 });
        assert_eq!(engine.cursor_for(10, 10), CursorHint::Move);
        engine.handle_event(InputEvent::LeftUp { x: 120, y: 75 });
    }

    #[test]
    fn cursor_hint_prioritizes_chrome_over_selection_geometry() {
        // 关闭放大镜:本测试只核对统一横条 chrome 与选区几何的优先级。
        let flags = FeatureFlags {
            magnifier: false,
            ..FeatureFlags::default()
        };
        let mut engine = SelectionEngine::new(320, 200, flags);
        drag(&mut engine, (40, 30), (200, 120)); // (40,30)-(200,120),320×200
                                                 // 横条按钮上 → 手型(即使该点也在选区边带/内部附近)。
        let toolbar = engine.unified_toolbar().expect("toolbar");
        let (_, first) = toolbar.buttons.first().copied().unwrap();
        let (bx, by) = first.center();
        assert_eq!(engine.cursor_for(bx, by), CursorHint::Pointer);
        // 选区几何 fallback 不受影响。
        assert_eq!(engine.cursor_for(120, 75), CursorHint::Move);
    }

    #[test]
    fn cursor_hint_menu_items_take_priority_when_menu_open() {
        let mut engine = new_engine();
        drag(&mut engine, (40, 30), (200, 120));
        engine.handle_event(InputEvent::RightDown { x: 150, y: 100 });
        assert_eq!(engine.state(), &EngineState::Menu);
        let items = engine.current_menu_items();
        let panel = composer::menu_panel(
            engine.metrics(),
            engine.menu_anchor(),
            engine.size(),
            &items,
        );
        let (_, first) = composer::menu_item_rects(engine.metrics(), panel, &items)
            .first()
            .copied()
            .unwrap();
        let (mx, my) = first.center();
        // 菜单项 → 手型;菜单外(即使曾在选区内部)→ 十字。
        assert_eq!(engine.cursor_for(mx, my), CursorHint::Pointer);
        assert_eq!(engine.cursor_for(5, 5), CursorHint::Crosshair);
    }

    #[test]
    fn cursor_hint_magnifier_panel_is_arrow() {
        let mut engine = new_engine();
        // 光标移到屏幕右下角附近:放大镜面板翻转到光标左上,覆盖 (200,100) 一带。
        engine.handle_event(InputEvent::PointerMove { x: 300, y: 180 });
        let panel = composer::magnifier_rect(engine.cursor(), engine.size(), 1.0);
        let (px, py) = panel.center();
        assert_eq!(engine.cursor_for(px, py), CursorHint::Arrow);
        // 面板外仍是十字;关闭放大镜开关后不再判定。
        assert_eq!(engine.cursor_for(10, 10), CursorHint::Crosshair);
        let mut off = new_engine();
        off.flags.magnifier = false;
        off.handle_event(InputEvent::PointerMove { x: 300, y: 180 });
        assert_eq!(off.cursor_for(px, py), CursorHint::Crosshair);
    }

    #[test]
    fn cursor_hints_disabled_pins_crosshair_across_chrome_and_selection() {
        // 关闭放大镜避开面板对探针的覆盖,只比较手柄/内部/横条/菜单。
        let base = FeatureFlags {
            magnifier: false,
            ..FeatureFlags::default()
        };
        let mut on = SelectionEngine::new(320, 200, base);
        drag(&mut on, (40, 30), (200, 120));
        assert_eq!(on.cursor_for(40, 30), CursorHint::ResizeNWSE);
        assert_eq!(on.cursor_for(120, 75), CursorHint::Move);

        // 关闭光标提示:同样的探针全部固定十字(三种壳共用本函数取提示)。
        let mut off = SelectionEngine::new(
            320,
            200,
            FeatureFlags {
                cursor_hints: false,
                ..base
            },
        );
        drag(&mut off, (40, 30), (200, 120));
        assert_eq!(off.cursor_for(40, 30), CursorHint::Crosshair);
        assert_eq!(off.cursor_for(120, 75), CursorHint::Crosshair);
        assert_eq!(off.cursor_for(10, 10), CursorHint::Crosshair);
        // 横条按钮与菜单项也不切手型。
        let toolbar = off.unified_toolbar().expect("toolbar");
        let (_, toolbar_rect) = toolbar.buttons[0];
        let (bx, by) = toolbar_rect.center();
        assert_eq!(off.cursor_for(bx, by), CursorHint::Crosshair);
        off.handle_event(InputEvent::RightDown { x: 200, y: 120 });
        let items = off.current_menu_items();
        let menu = composer::menu_panel(off.metrics(), off.menu_anchor(), off.size(), &items);
        let (_, item_rect) = composer::menu_item_rects(off.metrics(), menu, &items)[0];
        let (mx, my) = item_rect.center();
        assert_eq!(off.cursor_for(mx, my), CursorHint::Crosshair);
        // 固定十字不改变交互:Enter 仍确认当前选区。
        assert!(matches!(
            off.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false
            }),
            EngineOutcome::Confirmed(_)
        ));

        // 放大镜面板探针:开启时箭头,关闭光标提示后固定十字。
        let mut magnified = SelectionEngine::new(320, 200, FeatureFlags::default());
        magnified.handle_event(InputEvent::PointerMove { x: 300, y: 180 });
        let magnifier = composer::magnifier_rect(magnified.cursor(), magnified.size(), 1.0);
        let (px, py) = magnifier.center();
        assert_eq!(magnified.cursor_for(px, py), CursorHint::Arrow);
        let mut pinned = SelectionEngine::new(
            320,
            200,
            FeatureFlags {
                cursor_hints: false,
                ..FeatureFlags::default()
            },
        );
        pinned.handle_event(InputEvent::PointerMove { x: 300, y: 180 });
        assert_eq!(pinned.cursor_for(px, py), CursorHint::Crosshair);
    }

    #[test]
    fn terminal_keys_are_never_swallowed() {
        // 菜单打开时 Enter → 确认当前选区(不是 Redraw)。
        let mut engine = new_engine();
        drag(&mut engine, (40, 30), (200, 120));
        engine.handle_event(InputEvent::RightDown { x: 150, y: 100 });
        assert_eq!(engine.state(), &EngineState::Menu);
        assert!(matches!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false
            }),
            EngineOutcome::Confirmed(_)
        ));
        // EdgeResize 中 Esc → Cancelled(不依赖先收到 LeftUp)。
        let mut engine = new_engine();
        drag(&mut engine, (40, 30), (200, 120));
        engine.handle_event(InputEvent::LeftDown { x: 203, y: 100 });
        assert_eq!(
            engine.state(),
            &EngineState::AdjustingEdge {
                edge: EdgeKind::East
            }
        );
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false
            }),
            EngineOutcome::Cancelled
        );
        // 无选区 Enter 不伪装终态(Redraw),Esc 始终 Cancelled。
        let mut engine = new_engine();
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false
            }),
            EngineOutcome::Cancelled
        );
    }

    #[test]
    fn scene_reflects_engine_state_and_flags() {
        let mut engine = new_engine();
        let scene = engine.scene();
        assert!(!scene.toolbar_visible && !scene.menu_open && scene.selection.is_none());
        assert!(!scene.cursor_valid);
        assert_eq!(scene.cursor, (0, 0));
        drag(&mut engine, (40, 30), (200, 120));
        let scene = engine.scene();
        assert!(scene.toolbar_visible);
        assert!(!scene.more_open);
        assert_eq!(scene.selection, engine.selection());
        engine.handle_event(InputEvent::RightDown { x: 100, y: 60 });
        let scene = engine.scene();
        assert!(scene.menu_open && !scene.toolbar_visible);
        assert_eq!(scene.menu_anchor, (100, 60));
        // 只关 toolbar_* 时主行仍有标注/取消/更多,默认选中态横条仍可见。
        let off = FeatureFlags {
            inline_annotation: false,
            toolbar_copy: false,
            toolbar_save: false,
            toolbar_pin: false,
            ..FeatureFlags::default()
        };
        let mut bare = SelectionEngine::new(320, 200, off);
        drag(&mut bare, (40, 30), (200, 120));
        assert!(bare.scene().toolbar_visible);
        assert!(!composer::toolbar_buttons(off, false).contains(&SelectionAction::Copy));
        assert!(!composer::toolbar_buttons(off, false).contains(&SelectionAction::Save));
        let menu = composer::menu_items(off);
        assert!(!menu.contains(&SelectionAction::Copy));
        assert!(!menu.contains(&SelectionAction::Save));
        assert!(!menu.contains(&SelectionAction::Pin));
        assert!(!menu.contains(&SelectionAction::Annotate));
        assert!(menu.contains(&SelectionAction::Ocr));
        assert!(!menu.contains(&SelectionAction::Cancel));
    }

    #[test]
    fn fresh_cursor_stays_invalid_for_region_record_and_long_capture() {
        let cases = [
            FeatureFlags::default(),
            FeatureFlags {
                long_capture: true,
                ..FeatureFlags::default()
            },
            FeatureFlags {
                recording: true,
                recording_entry: true,
                record_fps: 30,
                ..FeatureFlags::default()
            },
        ];
        for flags in cases {
            let engine = SelectionEngine::new(320, 200, flags);
            let scene = engine.scene();
            assert!(!engine.cursor_valid());
            assert!(!scene.cursor_valid);
            assert_eq!(engine.cursor(), (0, 0));
            assert_eq!(scene.cursor, (0, 0));
            // 放大镜若按 (0,0) 布局会盖住这块探针;未知光标必须仍是十字。
            assert_eq!(engine.cursor_for(40, 40), CursorHint::Crosshair);
        }
    }

    #[test]
    fn seed_cursor_clamps_marks_valid_and_skips_snap() {
        let mut engine = snap_engine();
        engine.seed_cursor(-30, 5_000);
        assert!(engine.cursor_valid());
        assert_eq!(engine.cursor(), (0, 199));
        assert!(engine.scene().cursor_valid);
        assert_eq!(engine.scene().cursor, (0, 199));
        assert!(engine.snap_highlight().is_none());

        let mut engine = snap_engine();
        engine.seed_cursor(9_999, -8);
        assert_eq!(engine.cursor(), (319, 0));
        assert!(engine.scene().cursor_valid);
        assert!(engine.snap_highlight().is_none());

        let mut engine = snap_engine();
        engine.seed_cursor(50, 50);
        assert_eq!(engine.cursor(), (50, 50));
        assert!(engine.cursor_valid());
        assert!(
            engine.snap_highlight().is_none(),
            "seed must not query snap"
        );
        assert!(engine.take_snap_request().is_none());
        let panel = composer::magnifier_rect(engine.cursor(), engine.size(), 1.0);
        let (px, py) = panel.center();
        assert_eq!(engine.cursor_for(px, py), CursorHint::Arrow);
    }

    #[test]
    fn pointer_events_mark_cursor_valid_and_clamp() {
        let samples = [
            InputEvent::PointerMove { x: 12, y: 34 },
            InputEvent::LeftDown { x: 12, y: 34 },
            InputEvent::LeftUp { x: 12, y: 34 },
            InputEvent::RightDown { x: 12, y: 34 },
        ];
        for event in samples {
            let mut engine = new_engine();
            assert!(!engine.cursor_valid());
            engine.handle_event(event);
            assert!(engine.cursor_valid());
            assert!(engine.scene().cursor_valid);
            assert_eq!(engine.cursor(), (12, 34));
            assert_eq!(engine.scene().cursor, (12, 34));
        }

        let mut engine = new_engine();
        engine.handle_event(InputEvent::PointerMove { x: -40, y: 10_000 });
        assert_eq!(engine.cursor(), (0, 199));
        assert!(engine.scene().cursor_valid);
        engine.handle_event(InputEvent::LeftDown { x: 10_000, y: -1 });
        assert_eq!(engine.cursor(), (319, 0));
        engine.handle_event(InputEvent::LeftUp { x: -1, y: -1 });
        assert_eq!(engine.cursor(), (0, 0));
        assert!(engine.cursor_valid());
        engine.handle_event(InputEvent::RightDown { x: 500, y: 80 });
        assert_eq!(engine.cursor(), (319, 80));

        let mut fresh = new_engine();
        fresh.handle_event(InputEvent::Wheel { delta: 1 });
        fresh.handle_event(InputEvent::Key {
            key: LogicalKey::ArrowLeft,
            shift: false,
        });
        assert!(!fresh.cursor_valid());
        assert_eq!(fresh.cursor(), (0, 0));
        assert_eq!(fresh.cursor_for(40, 40), CursorHint::Crosshair);
    }

    #[test]
    fn chrome_hits_follow_scaled_metrics() {
        // 关闭即时标注:本测试只核对横条/手柄/菜单的 scale 派生。
        let flags = FeatureFlags {
            inline_annotation: false,
            ..FeatureFlags::default()
        };
        for scale in [1.5_f64, 2.0] {
            let mut engine = SelectionEngine::new(800, 600, flags).with_scale(scale);
            drag(&mut engine, (40, 30), (200, 120));
            let metrics = engine.metrics();
            let selection = engine.selection().unwrap();
            let toolbar = engine.unified_toolbar().unwrap();
            assert_eq!(toolbar.panel.height, metrics.bar_button, "scale {scale}");
            let (action, rect) = toolbar.buttons[0];
            let (cx, cy) = rect.center();
            assert_eq!(engine.hit_toolbar(cx, cy), Some(action), "scale {scale}");
            // 布局确实随 scale 派生:放大后的按钮边长/面板尺寸不同于 1.0 基准。
            let base_metrics = ChromeMetrics::for_scale(1.0);
            let base_toolbar = composer::unified_toolbar(
                base_metrics,
                selection,
                engine.size(),
                engine.flags(),
                engine.options.text_input,
            )
            .unwrap();
            assert!(rect.width >= metrics.bar_button, "scale {scale}");
            assert_ne!(rect.width, base_toolbar.buttons[0].1.width, "scale {scale}");
            assert_ne!(toolbar.panel.y, base_toolbar.panel.y, "scale {scale}");
            // 放大后落在 1.0 基准面板上方空隙的点(仍在选区外)不再命中。
            let (px, py) = (base_toolbar.panel.x + 2, base_toolbar.panel.y + 2);
            assert!(base_toolbar.buttons[0].1.contains(px, py));
            if py < rect.y {
                assert_ne!(engine.hit_toolbar(px, py), Some(action), "scale {scale}");
            }
            // 手柄命中半径随 scale 放大(1.0 基准半径外、缩放半径内仍命中)。
            let probe = selection.x as i32 + metrics.handle_hit_radius;
            assert_eq!(
                engine.cursor_for(probe, selection.y as i32),
                CursorHint::ResizeNWSE,
                "scale {scale}"
            );
            assert_ne!(
                engine.cursor_for(probe + 1, selection.y as i32),
                CursorHint::ResizeNWSE,
                "scale {scale}"
            );
            // 菜单项命中随 metrics 派生。
            engine.handle_event(InputEvent::RightDown { x: 300, y: 300 });
            assert_eq!(engine.state(), &EngineState::Menu);
            let items = engine.current_menu_items();
            let menu = composer::menu_panel(metrics, engine.menu_anchor(), engine.size(), &items);
            let (m_action, m_rect) = composer::menu_item_rects(metrics, menu, &items)[1];
            let (mx, my) = m_rect.center();
            assert_eq!(engine.hit_menu(mx, my), Some(m_action), "scale {scale}");
        }
    }

    // ---- 选区即时标注(统一横条)。----

    fn inline_engine(width: u32, height: u32) -> SelectionEngine {
        SelectionEngine::new(width, height, FeatureFlags::default()).with_annotation_options(
            AnnotationOptions {
                text_input: true,
                ..AnnotationOptions::default()
            },
        )
    }

    fn drag_selection(engine: &mut SelectionEngine, from: (i32, i32), to: (i32, i32)) {
        drag(engine, from, to);
    }

    /// 原生配置条的命中、选中反馈和局部重绘在常见 DPI 下保持一致。
    #[test]
    fn native_style_controls_hit_and_repaint_at_multiple_scales() {
        for scale in [1.0, 1.5, 2.0] {
            let mut engine = inline_engine(1600, 1000).with_scale(scale);
            drag_selection(&mut engine, (300, 180), (1100, 550));
            let frame = crate::capture::buffer::Frame {
                width: 1600,
                height: 1000,
                rgba: [240, 240, 240, 255].repeat(1600 * 1000),
                scale,
            };
            let composer = composer::Composer::new(&frame).unwrap();
            let mut pixels = vec![0; frame.rgba.len()];
            let mut previous = engine.scene();
            composer.compose_into_dirty(&previous, &engine.annotation_overlay(), &mut pixels, None);
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Mode(ToolMode::Line),
                shift: false,
            });
            let toolbar = engine.unified_toolbar().unwrap();
            assert!(toolbar.buttons.iter().all(|(action, rect)| rect.width
                == engine.metrics().bar_button
                    * if *action == SelectionAction::Copy {
                        2
                    } else {
                        1
                    }));
            let strip = composer::style_strip(
                engine.metrics(),
                toolbar.panel,
                engine.selection().unwrap(),
                engine.size(),
                AnnotationTool::Arrow,
            )
            .unwrap();
            for chip in [
                composer::StyleChip::Mode(ToolMode::Arrow),
                composer::StyleChip::Mode(ToolMode::Line),
                composer::StyleChip::Width(5.0),
            ] {
                let (_, rect) = strip
                    .chips
                    .iter()
                    .find(|(candidate, _)| *candidate == chip)
                    .unwrap();
                let (x, y) = rect.center();
                assert_eq!(engine.cursor_for(x, y), CursorHint::Pointer);
                let selection = engine.selection();
                engine.handle_event(InputEvent::LeftDown { x, y });
                engine.handle_event(InputEvent::LeftUp { x, y });
                assert_eq!(engine.selection(), selection);
                assert_eq!(engine.state, EngineState::Selected);
                let scene = engine.scene();
                let overlay = engine.annotation_overlay();
                let before = pixels.clone();
                let dirty =
                    composer.compose_into_dirty(&scene, &overlay, &mut pixels, Some(&previous));
                let expected = composer.compose_with_overlay(&scene, &overlay);
                assert!(
                    pixels == expected,
                    "style repaint differs from full composition at {scale}"
                );
                assert!(
                    dirty.contains(rect.x, rect.y)
                        && dirty.contains(rect.right() - 1, rect.bottom() - 1)
                );
                assert!(
                    pixels != before,
                    "style selection must have visible feedback"
                );
                previous = scene;
            }
            assert_eq!(engine.options.stroke_width, Some(5.0));
            assert_eq!(engine.annotation_overlay().mode, Some(ToolMode::Line));
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            });
            let scene = engine.scene();
            composer.compose_into_dirty(
                &scene,
                &engine.annotation_overlay(),
                &mut pixels,
                Some(&previous),
            );
            assert!(
                pixels == composer.compose_with_overlay(&scene, &engine.annotation_overlay()),
                "closing styles must erase the old strip"
            );
        }
    }

    /// 点击统一横条主行上指定动作的按钮中心,返回本次点击的引擎结果。
    fn click_toolbar_action(
        engine: &mut SelectionEngine,
        action: SelectionAction,
    ) -> EngineOutcome {
        let toolbar = engine.unified_toolbar().expect("toolbar");
        let (_, rect) = toolbar
            .buttons
            .into_iter()
            .find(|(candidate, _)| *candidate == action)
            .expect("toolbar button present");
        let (cx, cy) = rect.center();
        engine.handle_event(InputEvent::LeftDown { x: cx, y: cy });
        engine.handle_event(InputEvent::LeftUp { x: cx, y: cy })
    }

    /// 打开右键菜单并点击指定菜单项,返回本次点击的引擎结果。
    fn click_menu_action(engine: &mut SelectionEngine, action: SelectionAction) -> EngineOutcome {
        engine.handle_event(InputEvent::RightDown { x: 300, y: 300 });
        let items = engine.current_menu_items();
        let metrics = engine.metrics();
        let panel = composer::menu_panel(metrics, engine.menu_anchor(), engine.size(), &items);
        let (_, rect) = composer::menu_item_rects(metrics, panel, &items)
            .into_iter()
            .find(|(candidate, _)| *candidate == action)
            .expect("menu item present");
        let (cx, cy) = rect.center();
        engine.handle_event(InputEvent::LeftDown { x: cx, y: cy });
        engine.handle_event(InputEvent::LeftUp { x: cx, y: cy })
    }

    /// 展开「更多」面板。
    fn open_more_panel(engine: &mut SelectionEngine) {
        if engine.more_open() {
            return;
        }
        let outcome = click_toolbar_action(engine, SelectionAction::More);
        assert_eq!(outcome, EngineOutcome::Redraw);
        assert!(engine.more_open(), "「更多」应展开");
    }

    /// 点击指定动作:主行直接点;「更多」面板内先展开再点。
    fn click_action(engine: &mut SelectionEngine, action: SelectionAction) -> EngineOutcome {
        let on_bar = engine
            .unified_toolbar()
            .map(|toolbar| {
                toolbar
                    .buttons
                    .iter()
                    .any(|(candidate, _)| *candidate == action)
            })
            .unwrap_or(false);
        if on_bar {
            return click_toolbar_action(engine, action);
        }
        open_more_panel(engine);
        let (panel, items) = engine.more_panel().expect("more panel");
        let (_, rect) = items
            .into_iter()
            .find(|(candidate, _)| *candidate == action)
            .expect("more item present");
        let (cx, cy) = rect.center();
        assert!(panel.contains(cx, cy));
        engine.handle_event(InputEvent::LeftDown { x: cx, y: cy });
        engine.handle_event(InputEvent::LeftUp { x: cx, y: cy })
    }

    /// 面板矩形整体位于选区之外(下方/上方/侧面任一方向)。
    fn panel_is_outside_selection(panel: composer::IntRect, selection: PhysicalRect) -> bool {
        let sel = composer::IntRect::from(selection);
        panel.bottom() <= sel.y
            || panel.y >= sel.bottom()
            || panel.right() <= sel.x
            || panel.x >= sel.right()
    }

    /// 有效选区固定后只有一条横条:主行按开关矩阵,位置在选区外;
    /// 「更多」含收进的工具/重做/删除及开关允许的贴图/取字。
    #[test]
    fn fixed_selection_shows_single_unified_toolbar() {
        let mut engine = inline_engine(1600, 900);
        drag_selection(&mut engine, (40, 30), (700, 200));
        // 选中态即显示统一横条(无第二阶段标注条)。
        assert!(engine.scene().toolbar_visible);
        assert!(!engine.scene().more_open);
        let toolbar = engine.unified_toolbar().expect("toolbar");
        let metrics = engine.metrics();
        assert_eq!(
            toolbar.panel.height, metrics.bar_button,
            "统一横条必须为一行"
        );
        assert!(
            panel_is_outside_selection(toolbar.panel, engine.selection().unwrap()),
            "横条必须位于选区外: {:?}",
            toolbar.panel
        );
        let buttons: Vec<SelectionAction> = toolbar.buttons.iter().map(|(a, _)| *a).collect();
        assert!(buttons.contains(&SelectionAction::Tool(AnnotationTool::Arrow)));
        assert!(buttons.contains(&SelectionAction::Pin));
        assert!(buttons.contains(&SelectionAction::Save));
        assert!(buttons.contains(&SelectionAction::Copy));
        assert!(buttons.contains(&SelectionAction::Cancel));
        assert!(toolbar
            .buttons
            .iter()
            .all(|(_, rect)| rect.y == toolbar.panel.y));
        assert!(!buttons.contains(&SelectionAction::Ocr));
        assert!(!buttons.contains(&SelectionAction::Recording));
        open_more_panel(&mut engine);
        let (panel, items) = engine.more_panel().expect("more panel");
        let actions: Vec<SelectionAction> = items.iter().map(|(a, _)| *a).collect();
        assert!(actions.contains(&SelectionAction::Ocr));
        assert!(actions.contains(&SelectionAction::Delete));
        assert!(
            !actions.contains(&SelectionAction::Copy) || !buttons.contains(&SelectionAction::Copy)
        );
        for action in &buttons {
            if *action != SelectionAction::More {
                assert!(!actions.contains(action), "{action:?} 不应同时在主行和菜单");
            }
        }
        // 空间充足时面板在工具条下方，右侧对齐「更多」按钮。
        assert!(panel.y >= 0 && panel.right() <= 1600);
        let toolbar = engine.unified_toolbar().unwrap();
        let (_, more_rect) = toolbar.buttons.last().copied().unwrap();
        assert!(panel.y > more_rect.bottom() && panel.bottom() <= 900);
        assert_eq!(panel.right(), more_rect.right());

        // 平台无文本输入通道:主行不含文字工具。
        let mut no_text = SelectionEngine::new(800, 600, FeatureFlags::default());
        drag_selection(&mut no_text, (40, 30), (760, 560));
        let buttons: Vec<SelectionAction> = engine_buttons(&no_text);
        assert!(!buttons.contains(&SelectionAction::Tool(AnnotationTool::Text)));

        // 关闭复制/保存:主行与「更多」均无该项且顺序不变。
        let mut restricted = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                toolbar_copy: false,
                toolbar_save: false,
                toolbar_pin: false,
                ocr_entry: false,
                ..FeatureFlags::default()
            },
        )
        .with_annotation_options(AnnotationOptions {
            text_input: true,
            ..AnnotationOptions::default()
        });
        drag_selection(&mut restricted, (40, 30), (760, 560));
        let buttons: Vec<SelectionAction> = engine_buttons(&restricted);
        assert!(!buttons.contains(&SelectionAction::Copy));
        assert!(!buttons.contains(&SelectionAction::Save));
        assert!(!buttons.contains(&SelectionAction::Pin));
        assert!(buttons.contains(&SelectionAction::Cancel));
        let arrow_visible = buttons.contains(&SelectionAction::Tool(AnnotationTool::Arrow))
            || restricted
                .unified_toolbar()
                .unwrap()
                .menu
                .contains(&SelectionAction::Tool(AnnotationTool::Arrow));
        assert!(arrow_visible, "箭头要么在主行,要么在溢出菜单");
        assert_eq!(
            restricted.unified_toolbar().unwrap().panel.height,
            restricted.metrics().bar_button
        );
        open_more_panel(&mut restricted);
        let actions: Vec<SelectionAction> = restricted
            .more_panel()
            .expect("more panel")
            .1
            .iter()
            .map(|(a, _)| *a)
            .collect();
        assert!(actions.contains(&SelectionAction::Qr));
        assert!(actions.contains(&SelectionAction::Delete));
        assert!(!actions.contains(&SelectionAction::Ocr));
        assert!(!actions
            .iter()
            .any(|action| matches!(action, SelectionAction::Mode(_))));
    }

    fn engine_buttons(engine: &SelectionEngine) -> Vec<SelectionAction> {
        engine
            .unified_toolbar()
            .expect("toolbar")
            .buttons
            .iter()
            .map(|(a, _)| *a)
            .collect()
    }

    #[test]
    fn tool_shortcut_selects_tool_and_toggle_deselects() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Tool(AnnotationTool::Ellipse),
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.tool(), Some(AnnotationTool::Ellipse));
        // 横条仍可见(单一 chrome),选中态持续。
        assert!(engine.scene().toolbar_visible);
        // 再次按下同一工具取消选中。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Ellipse),
            shift: false,
        });
        assert_eq!(engine.tool(), None);
        // 无选区/关闭开关:工具快捷键忽略,不产生图元。
        let mut off = SelectionEngine::new(
            320,
            200,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        );
        drag(&mut off, (20, 20), (100, 80));
        off.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Rect),
            shift: false,
        });
        assert_eq!(off.tool(), None);
    }

    /// Esc 分层:文字编辑 → 「更多」面板 → 工具选中 → 取消截图;
    /// 各层均保留选区与标注。
    #[test]
    fn escape_layers_more_tool_then_cancel() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        click_action(
            &mut engine,
            SelectionAction::Tool(AnnotationTool::Highlighter),
        );
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::PointerMove { x: 400, y: 420 });
        engine.handle_event(InputEvent::LeftUp { x: 400, y: 420 });
        assert_eq!(engine.annotations().len(), 1);
        // 「更多」面板内选工具:立即选中并关面板。
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Mosaic));
        assert_eq!(engine.tool(), Some(AnnotationTool::Mosaic));
        assert!(!engine.more_open());
        // 重新展开「更多」面板,验证 Esc 分层。
        open_more_panel(&mut engine);
        assert!(engine.more_open());
        // 第一次 Esc:收起「更多」面板,保留工具与标注。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert!(!engine.more_open());
        assert_eq!(engine.tool(), Some(AnnotationTool::Mosaic));
        assert_eq!(engine.annotations().len(), 1);
        assert!(engine.selection().is_some());
        // 第二次 Esc:取消工具选中,保留标注与选区。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.tool(), None);
        assert_eq!(engine.annotations().len(), 1);
        assert!(engine.scene().toolbar_visible);
        // 第三次 Esc:取消整个选区会话。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Cancelled
        );
    }

    #[test]
    fn annotate_action_falls_back_to_shell_when_inline_disabled() {
        let mut engine = SelectionEngine::new(
            320,
            200,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        );
        drag(&mut engine, (40, 30), (200, 120));
        let row = engine_buttons(&engine);
        assert!(row.contains(&SelectionAction::Cancel));
        assert!(row.contains(&SelectionAction::Save) || row.contains(&SelectionAction::Copy));
        assert_eq!(
            engine.unified_toolbar().unwrap().panel.height,
            engine.metrics().bar_button
        );
        open_more_panel(&mut engine);
        let actions: Vec<SelectionAction> = engine
            .more_panel()
            .expect("more panel")
            .1
            .iter()
            .map(|(a, _)| *a)
            .collect();
        assert!(actions.contains(&SelectionAction::Ocr));
        assert!(actions.contains(&SelectionAction::Qr));
        assert!(!actions.contains(&SelectionAction::Annotate));
        assert!(row.contains(&SelectionAction::Pin) || actions.contains(&SelectionAction::Pin));
        // 点「标注」打开预览编辑器:动作交回会话层。
        assert_eq!(
            click_toolbar_action(&mut engine, SelectionAction::Annotate),
            EngineOutcome::Action(SelectionAction::Annotate)
        );
    }

    #[test]
    fn toolbar_cancel_cancels_session() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (400, 280));
        assert_eq!(
            click_toolbar_action(&mut engine, SelectionAction::Cancel),
            EngineOutcome::Cancelled
        );
    }

    /// 即时标注开启时菜单「标注」由引擎内部消费(无-op:工具已直接可用)。
    #[test]
    fn menu_annotate_is_internal_noop_when_inline_enabled() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 480));
        let buttons = engine_buttons(&engine);
        assert!(!buttons.contains(&SelectionAction::Annotate));
        assert!(!engine
            .current_menu_items()
            .contains(&SelectionAction::Annotate));
        assert!(engine.scene().toolbar_visible);
    }

    /// 标注草稿绘制中横条隐藏,松开后恢复(Snipaste/macOS 通行做法,
    /// 避免拖动时横条跳动占位);初次拖选区(Dragging)与手柄调整同理隐藏。
    #[test]
    fn toolbar_hides_while_drawing_and_reappears_on_release() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 480));
        assert!(engine.scene().toolbar_visible);
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Rect));
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 200 });
        assert!(matches!(engine.state(), EngineState::Drawing { .. }));
        assert!(
            !engine.scene().toolbar_visible,
            "drawing draft hides the toolbar"
        );
        engine.handle_event(InputEvent::PointerMove { x: 320, y: 320 });
        assert!(!engine.scene().toolbar_visible);
        engine.handle_event(InputEvent::LeftUp { x: 320, y: 320 });
        assert!(
            engine.scene().toolbar_visible,
            "toolbar returns after release"
        );
    }

    #[test]
    fn drawing_tools_commit_annotations_and_support_undo_redo_delete() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));

        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Rect));
        assert_eq!(engine.tool(), Some(AnnotationTool::Rect));
        // 选区内(避开横条)拖出矩形。
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        assert!(matches!(engine.state(), EngineState::Drawing { .. }));
        engine.handle_event(InputEvent::PointerMove { x: 420, y: 420 });
        engine.handle_event(InputEvent::LeftUp { x: 420, y: 420 });
        assert_eq!(engine.state(), &EngineState::Selected);
        assert_eq!(engine.annotations().len(), 1);
        assert!(matches!(engine.annotations()[0], Annotation::Rect { .. }));

        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Ellipse));
        engine.handle_event(InputEvent::LeftDown { x: 250, y: 320 });
        engine.handle_event(InputEvent::PointerMove { x: 450, y: 440 });
        engine.handle_event(InputEvent::LeftUp { x: 450, y: 440 });
        assert_eq!(engine.annotations().len(), 2);

        // Ctrl+Z 撤销、Ctrl+Y 重做(平台壳映射为 LogicalKey)。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Undo,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.annotations().len(), 1);
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Redo,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.annotations().len(), 2);

        // 光标停在最后一个图元内:Delete 删除它,Undo 恢复。
        engine.handle_event(InputEvent::PointerMove { x: 450, y: 440 });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Delete,
            shift: false,
        });
        assert_eq!(engine.annotations().len(), 1);
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Undo,
            shift: false,
        });
        assert_eq!(engine.annotations().len(), 2);

        // 退化草稿不入栈(2px 高低于 MIN_DRAW_SIZE)。
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Rect));
        engine.handle_event(InputEvent::LeftDown { x: 500, y: 300 });
        engine.handle_event(InputEvent::PointerMove { x: 520, y: 301 });
        engine.handle_event(InputEvent::LeftUp { x: 520, y: 301 });
        assert_eq!(engine.annotations().len(), 2);
    }

    #[test]
    fn freehand_tools_collect_points_and_commit() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        // 画笔并入荧光笔:模式快捷键选中荧光笔并落 Pen 图元。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Mode(ToolMode::Pen),
            shift: false,
        });
        assert_eq!(engine.tool(), Some(AnnotationTool::Highlighter));
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        for point in [(220, 320), (260, 360), (300, 380)] {
            engine.handle_event(InputEvent::PointerMove {
                x: point.0,
                y: point.1,
            });
        }
        engine.handle_event(InputEvent::LeftUp { x: 300, y: 380 });
        match &engine.annotations()[0] {
            Annotation::Pen { points, .. } => assert!(points.len() >= 3),
            other => panic!("expected pen, got {other:?}"),
        }

        // Esc 取消工具选中;再经模式入口切回荧光笔默认模式(画笔模式会
        // 持续生效,与预览编辑器的 activeModes 一致)。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Escape,
            shift: false,
        });
        click_action(
            &mut engine,
            SelectionAction::Tool(AnnotationTool::Highlighter),
        );
        assert_eq!(engine.tool(), Some(AnnotationTool::Highlighter));
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 400 });
        engine.handle_event(InputEvent::PointerMove { x: 320, y: 430 });
        engine.handle_event(InputEvent::LeftUp { x: 320, y: 430 });
        assert!(matches!(
            engine.annotations()[1],
            Annotation::Highlighter { .. }
        ));
    }

    /// R5/R19:逐项工具开关控制创建入口——被关闭的工具不出现在主行/「更多」,
    /// 快捷键与面板点击都不再选中;已开启的工具不受影响。
    #[test]
    fn tool_toggles_gate_entry_and_selection() {
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                tools: ToolToggles {
                    rect: false,
                    spotlight: true,
                    ..ToolToggles::default()
                },
                ..FeatureFlags::default()
            },
        )
        .with_annotation_options(AnnotationOptions {
            text_input: true,
            ..AnnotationOptions::default()
        });
        drag_selection(&mut engine, (40, 30), (760, 560));
        // 主行不含被关闭的矩形;「更多」出现默认关闭、现被开启的聚光灯。
        let buttons = engine_buttons(&engine);
        assert!(!buttons.contains(&SelectionAction::Tool(AnnotationTool::Rect)));
        open_more_panel(&mut engine);
        let actions: Vec<SelectionAction> = engine
            .more_panel()
            .expect("more panel")
            .1
            .iter()
            .map(|(a, _)| *a)
            .collect();
        assert!(actions.contains(&SelectionAction::Tool(AnnotationTool::Spotlight)));
        // 快捷键:关闭的矩形忽略,开启的聚光灯选中。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Rect),
            shift: false,
        });
        assert_eq!(engine.tool(), None);
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Spotlight),
            shift: false,
        });
        assert_eq!(engine.tool(), Some(AnnotationTool::Spotlight));
        // 合并模式入口随所属工具开关:关闭马赛克后模糊模式不可选。
        let mut restricted = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                tools: ToolToggles {
                    mosaic: false,
                    ..ToolToggles::default()
                },
                ..FeatureFlags::default()
            },
        );
        drag_selection(&mut restricted, (40, 30), (760, 560));
        restricted.handle_event(InputEvent::Key {
            key: LogicalKey::Mode(ToolMode::Blur),
            shift: false,
        });
        assert_eq!(restricted.tool(), None);
        restricted.handle_event(InputEvent::Key {
            key: LogicalKey::Mode(ToolMode::Line),
            shift: false,
        });
        assert_eq!(restricted.tool(), Some(AnnotationTool::Arrow));
    }

    /// R5:合并模式快捷键(L/P/B)选中所属工具并决定草稿图元类型。
    #[test]
    fn merged_mode_shortcuts_select_owner_and_shape_draft() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        // L → 箭头工具 + 直线模式。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Mode(ToolMode::Line),
            shift: false,
        });
        assert_eq!(engine.tool(), Some(AnnotationTool::Arrow));
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::PointerMove { x: 320, y: 380 });
        engine.handle_event(InputEvent::LeftUp { x: 320, y: 380 });
        assert!(matches!(engine.annotations()[0], Annotation::Line { .. }));
        // B → 马赛克工具 + 模糊模式。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Escape,
            shift: false,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Mode(ToolMode::Blur),
            shift: false,
        });
        assert_eq!(engine.tool(), Some(AnnotationTool::Mosaic));
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::PointerMove { x: 300, y: 360 });
        engine.handle_event(InputEvent::LeftUp { x: 300, y: 360 });
        // 100×60 的模糊草稿:短边/8 取整 → 8,与预览 blurSigma 同值。
        assert!(matches!(
            engine.annotations()[1],
            Annotation::Blur { sigma, .. } if (sigma - 8.0).abs() < f64::EPSILON
        ));
        // 横条上的马赛克按钮切回默认模式(模糊只留在「更多」)。
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Mosaic));
        assert_eq!(engine.tool(), Some(AnnotationTool::Mosaic));
        engine.handle_event(InputEvent::LeftDown { x: 380, y: 300 });
        engine.handle_event(InputEvent::PointerMove { x: 460, y: 360 });
        engine.handle_event(InputEvent::LeftUp { x: 460, y: 360 });
        // 引擎 scale 1.0:块边长 12,与预览 mosaicBlock 同值。
        assert!(matches!(
            engine.annotations()[2],
            Annotation::Mosaic { block, .. } if block == 12
        ));
    }

    /// 草稿入栈下限与马赛克/模糊参数是选区壳与预览编辑器共享的数值契约:
    /// 两侧漂移会让壳上草稿与最终导出的隐私处理不一致(马赛克块越小越容易
    /// 读出原文)。这里按字面值锁定规则本身。
    #[test]
    fn draft_metrics_mirror_the_preview_editor_rules() {
        assert_eq!(mosaic_block(0.0), 12);
        assert_eq!(mosaic_block(1.0), 12);
        assert_eq!(mosaic_block(2.0), 24);
        assert_eq!(mosaic_block(2.5), 30);

        // 短边自适应,夹在 3..=48。
        assert_eq!(blur_sigma(8.0, 8.0), 3.0);
        assert_eq!(blur_sigma(80.0, 40.0), 5.0);
        assert_eq!(blur_sigma(400.0, 300.0), 38.0);
        assert_eq!(blur_sigma(4000.0, 4000.0), 48.0);

        assert_eq!(polyline_length(&[]), 0.0);
        assert_eq!(polyline_length(&[Point { x: 3.0, y: 4.0 }]), 0.0);
        assert_eq!(
            polyline_length(&[
                Point { x: 0.0, y: 0.0 },
                Point { x: 3.0, y: 4.0 },
                Point { x: 3.0, y: 5.0 },
            ]),
            6.0
        );

        // 入栈下限:矩形两边都要达到 MIN_DRAW_SIZE,箭头按长度判定,
        // 画笔/荧光笔不足 1 像素的折线丢弃。
        let rect = |width: f64, height: f64| Annotation::Rect {
            x: 0.0,
            y: 0.0,
            width,
            height,
            color: DEFAULT_COLOR.to_string(),
            stroke_width: None,
            filled: false,
            dashed: false,
        };
        assert!(!is_meaningful_draft(&rect(3.0, 2.0)));
        assert!(is_meaningful_draft(&rect(3.0, 3.0)));
        assert!(is_meaningful_draft(&rect(-3.0, -3.0)));
        assert!(!is_meaningful_draft(&Annotation::Arrow {
            from: Point { x: 0.0, y: 0.0 },
            to: Point { x: 2.0, y: 2.0 },
            color: DEFAULT_COLOR.to_string(),
            stroke_width: None,
            bidirectional: false,
            curve_offset: None,
        }));
        assert!(is_meaningful_draft(&Annotation::Arrow {
            from: Point { x: 0.0, y: 0.0 },
            to: Point { x: 3.0, y: 4.0 },
            color: DEFAULT_COLOR.to_string(),
            stroke_width: None,
            bidirectional: false,
            curve_offset: None,
        }));
        assert!(!is_meaningful_draft(&Annotation::Pen {
            points: vec![Point { x: 0.0, y: 0.0 }],
            color: DEFAULT_COLOR.to_string(),
            stroke_width: None,
        }));
        assert!(is_meaningful_draft(&Annotation::Pen {
            points: vec![Point { x: 0.0, y: 0.0 }, Point { x: 0.0, y: 1.5 }],
            color: DEFAULT_COLOR.to_string(),
            stroke_width: None,
        }));
    }

    /// R5:新增拖拽工具(聚光灯/放大镜/内容擦除)可创建并撤销。
    #[test]
    fn new_drag_tools_create_and_undo_annotations() {
        let tools = ToolToggles {
            spotlight: true,
            magnifier: true,
            erase: true,
            ..ToolToggles::default()
        };
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                tools,
                ..FeatureFlags::default()
            },
        );
        drag_selection(&mut engine, (40, 30), (760, 560));
        for (tool, probe) in [
            (AnnotationTool::Spotlight, 0),
            (AnnotationTool::Magnifier, 1),
            (AnnotationTool::Erase, 2),
        ] {
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Tool(tool),
                shift: false,
            });
            assert_eq!(engine.tool(), Some(tool), "{tool:?}");
            engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
            engine.handle_event(InputEvent::PointerMove { x: 320, y: 380 });
            engine.handle_event(InputEvent::LeftUp { x: 320, y: 380 });
            assert!(
                engine.annotations().len() > probe,
                "{tool:?} annotation must be committed"
            );
        }
        let expected = engine.annotations().len();
        assert!(matches!(
            engine.annotations()[0],
            Annotation::Spotlight { dim, .. } if dim == crate::annotate::DEFAULT_SPOTLIGHT_DIM
        ));
        assert!(matches!(
            engine.annotations()[1],
            Annotation::Magnifier { zoom, .. }
                if (zoom - crate::annotate::DEFAULT_MAGNIFIER_ZOOM).abs() < f64::EPSILON
        ));
        assert!(matches!(engine.annotations()[2], Annotation::Erase { .. }));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Undo,
            shift: false,
        });
        assert_eq!(engine.annotations().len(), expected - 1);
    }

    /// R5:对话气泡绘制后进入文本编辑,提交文本写回气泡;空白提交保留空气泡。
    #[test]
    fn bubble_tool_draws_then_edits_text_in_place() {
        let tools = ToolToggles {
            bubble: true,
            ..ToolToggles::default()
        };
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                tools,
                ..FeatureFlags::default()
            },
        )
        .with_annotation_options(AnnotationOptions {
            text_input: true,
            ..AnnotationOptions::default()
        });
        drag_selection(&mut engine, (40, 30), (760, 560));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Bubble),
            shift: false,
        });
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::PointerMove { x: 360, y: 380 });
        engine.handle_event(InputEvent::LeftUp { x: 360, y: 380 });
        // 气泡已入栈且立即进入文本编辑会话。
        assert!(matches!(engine.annotations()[0], Annotation::Bubble { .. }));
        assert!(engine.text_edit().is_some());
        engine.handle_event(InputEvent::Text("你好".into()));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Enter,
            shift: false,
        });
        match &engine.annotations()[0] {
            Annotation::Bubble { text, .. } => assert_eq!(text, "你好"),
            other => panic!("expected bubble, got {other:?}"),
        }
        // 不产生额外的文字图元;撤销一次移除气泡。
        assert_eq!(engine.annotations().len(), 1);
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Undo,
            shift: false,
        });
        assert!(engine.annotations().is_empty());
    }

    /// 单击对话气泡就放下默认大小并进入输入,不必先拖出矩形。
    #[test]
    fn bubble_click_places_a_default_bubble() {
        let tools = ToolToggles {
            bubble: true,
            ..ToolToggles::default()
        };
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                tools,
                ..FeatureFlags::default()
            },
        )
        .with_annotation_options(AnnotationOptions {
            text_input: true,
            ..AnnotationOptions::default()
        });
        drag_selection(&mut engine, (40, 30), (760, 560));
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Bubble));
        assert_eq!(engine.tool(), Some(AnnotationTool::Bubble));
        engine.handle_event(InputEvent::LeftDown { x: 220, y: 180 });
        engine.handle_event(InputEvent::LeftUp { x: 220, y: 180 });
        match &engine.annotations()[0] {
            Annotation::Bubble {
                width,
                height,
                text,
                ..
            } => {
                assert!(*width >= 100.0, "width {width}");
                assert!(*height >= 40.0, "height {height}");
                assert!(text.is_empty());
            }
            other => panic!("expected bubble, got {other:?}"),
        }
        assert!(engine.text_edit().is_some());
    }

    /// R5:气泡编辑中按 Esc 放弃会话后,残留回写目标不得把后续文字编辑
    /// 写回旧气泡;切换文字工具提交必须新建文字图元。
    #[test]
    fn bubble_edit_escape_then_text_tool_creates_new_annotation() {
        let tools = ToolToggles {
            bubble: true,
            ..ToolToggles::default()
        };
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                tools,
                ..FeatureFlags::default()
            },
        )
        .with_annotation_options(AnnotationOptions {
            text_input: true,
            ..AnnotationOptions::default()
        });
        drag_selection(&mut engine, (40, 30), (760, 560));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Bubble),
            shift: false,
        });
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::PointerMove { x: 360, y: 380 });
        engine.handle_event(InputEvent::LeftUp { x: 360, y: 380 });
        assert!(engine.text_edit().is_some());
        // Esc 放弃编辑会话:不写回文本。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Escape,
            shift: false,
        });
        assert!(engine.text_edit().is_none());
        // 切换文字工具并提交:必须新建文字图元,而不是写回空气泡。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Text),
            shift: false,
        });
        engine.handle_event(InputEvent::LeftDown { x: 500, y: 200 });
        engine.handle_event(InputEvent::Text("after".into()));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Enter,
            shift: false,
        });
        assert_eq!(engine.annotations().len(), 2);
        match &engine.annotations()[0] {
            Annotation::Bubble { text, .. } => assert_eq!(text, ""),
            other => panic!("expected empty bubble, got {other:?}"),
        }
        match &engine.annotations()[1] {
            Annotation::Text { text, .. } => assert_eq!(text, "after"),
            other => panic!("expected text, got {other:?}"),
        }
    }

    /// R5:气泡编辑会话存续期间标注栈被撤销/重做/删除改变时,回写目标
    /// 索引随之失效,后续提交不得写回已移位/移除的图元。
    #[test]
    fn annotation_stack_mutation_invalidates_bubble_edit_target() {
        let tools = ToolToggles {
            bubble: true,
            ..ToolToggles::default()
        };
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                tools,
                ..FeatureFlags::default()
            },
        )
        .with_annotation_options(AnnotationOptions {
            text_input: true,
            ..AnnotationOptions::default()
        });
        drag_selection(&mut engine, (40, 30), (760, 560));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Bubble),
            shift: false,
        });
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::PointerMove { x: 360, y: 380 });
        engine.handle_event(InputEvent::LeftUp { x: 360, y: 380 });
        assert!(engine.bubble_edit.is_some());
        // 栈变化(撤销移除编辑中的气泡)后回写目标必须失效。
        assert!(engine.undo_annotation());
        assert!(engine.bubble_edit.is_none());
        // 撤销可重做(重新插入气泡),回写目标同样不得残留旧索引。
        assert!(engine.redo_annotation());
        assert!(engine.bubble_edit.is_none());
        // 此后提交文本必须新建文字图元,而不是写回重入栈的气泡。
        engine.handle_event(InputEvent::Text("next".into()));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Enter,
            shift: false,
        });
        assert_eq!(engine.annotations().len(), 2);
        match &engine.annotations()[1] {
            Annotation::Text { text, .. } => assert_eq!(text, "next"),
            other => panic!("expected text, got {other:?}"),
        }
    }

    /// R5:贴纸工具点击落默认素材,钳制在选区内。
    #[test]
    fn sticker_tool_places_default_sticker_inside_selection() {
        let tools = ToolToggles {
            sticker: true,
            ..ToolToggles::default()
        };
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                tools,
                ..FeatureFlags::default()
            },
        );
        drag_selection(&mut engine, (40, 30), (200, 180));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Sticker),
            shift: false,
        });
        // 点击贴着选区右下角:贴纸钳制在选区内。
        engine.handle_event(InputEvent::LeftDown { x: 190, y: 170 });
        engine.handle_event(InputEvent::LeftUp { x: 190, y: 170 });
        let selection = engine.selection().unwrap();
        match &engine.annotations()[0] {
            Annotation::Sticker {
                x,
                y,
                width,
                height,
                sticker,
            } => {
                assert_eq!(sticker, "star");
                assert!(*x >= selection.x as f64);
                assert!(*y >= selection.y as f64);
                assert!(
                    *x + *width <= (selection.x + selection.width) as f64,
                    "sticker must stay inside selection"
                );
                assert!(
                    *y + *height <= (selection.y + selection.height) as f64,
                    "sticker must stay inside selection"
                );
            }
            other => panic!("expected sticker, got {other:?}"),
        }
    }

    #[test]
    fn tool_toggles_default_on_for_primary_and_more() {
        let toggles = ToolToggles::default();
        for tool in AnnotationTool::ALL {
            assert!(toggles.enabled(tool), "{tool:?} 应默认可用");
        }
    }

    /// R5:工具注册表覆盖主行与「更多」,两类不重叠;模式归属与默认模式声明一致。
    #[test]
    fn registry_covers_primary_and_more_tools() {
        // 主行/「更多」不重叠且覆盖全部注册表工具。
        let primary: Vec<_> = AnnotationTool::PRIMARY.to_vec();
        let more: Vec<_> = AnnotationTool::MORE.to_vec();
        assert_eq!(primary.len() + more.len(), AnnotationTool::ALL.len());
        for tool in more {
            assert!(
                !primary.contains(&tool),
                "{tool:?} 不得同时出现在主行与更多"
            );
        }
        // 模式归属与默认模式声明一致。
        for mode in ToolMode::ALL {
            let tool = mode.tool();
            assert!(
                tool.modes().contains(&mode),
                "{mode:?} 未声明在所属工具的模式表"
            );
            assert!(
                tool.default_mode().is_some(),
                "{tool:?} 声明了模式却无默认模式"
            );
        }
    }

    #[test]
    fn number_tool_places_incrementing_values_and_reuses_after_undo() {
        let mut engine = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                tools: ToolToggles {
                    number: true,
                    ..ToolToggles::default()
                },
                ..FeatureFlags::default()
            },
        )
        .with_annotation_options(AnnotationOptions {
            text_input: true,
            number_start: 5,
            ..AnnotationOptions::default()
        });
        drag_selection(&mut engine, (40, 30), (760, 560));
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Number));
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::LeftUp { x: 200, y: 300 });
        engine.handle_event(InputEvent::LeftDown { x: 260, y: 300 });
        engine.handle_event(InputEvent::LeftUp { x: 260, y: 300 });
        let values: Vec<u32> = engine
            .annotations()
            .iter()
            .filter_map(|op| match op {
                Annotation::Number { value, .. } => Some(*value),
                _ => None,
            })
            .collect();
        assert_eq!(values, [5, 6]);
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Undo,
            shift: false,
        });
        engine.handle_event(InputEvent::LeftDown { x: 320, y: 300 });
        engine.handle_event(InputEvent::LeftUp { x: 320, y: 300 });
        let last = engine.annotations().last().cloned().unwrap();
        assert!(matches!(last, Annotation::Number { value: 6, .. }));
    }

    #[test]
    fn text_tool_edits_commits_and_cancels() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Text));
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::LeftUp { x: 200, y: 300 });
        assert!(engine.text_edit().is_some());
        // IME 组合串 + 直入字符;Enter 提交。
        engine.handle_event(InputEvent::Composition("zhong".into()));
        engine.handle_event(InputEvent::Text("中".into()));
        assert_eq!(engine.text_edit().unwrap().text, "中");
        assert!(engine.text_edit().unwrap().preedit.is_empty());
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Enter,
            shift: false,
        });
        match &engine.annotations()[0] {
            Annotation::Text { text, x, y, .. } => {
                assert_eq!(text, "中");
                assert_eq!((*x, *y), (200.0, 300.0));
            }
            other => panic!("expected text, got {other:?}"),
        }
        // 空白文本提交丢弃;Esc 取消编辑不产生图元。
        engine.handle_event(InputEvent::LeftDown { x: 300, y: 400 });
        engine.handle_event(InputEvent::LeftUp { x: 300, y: 400 });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Enter,
            shift: false,
        });
        assert_eq!(engine.annotations().len(), 1);
        engine.handle_event(InputEvent::Text("x".into()));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Escape,
            shift: false,
        });
        assert!(engine.text_edit().is_none());
        assert_eq!(engine.annotations().len(), 1);
    }

    #[test]
    fn composing_does_not_commit_or_modify_the_annotation() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Text));
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::LeftUp { x: 200, y: 300 });
        engine.handle_event(InputEvent::Text("你好".into()));
        engine.handle_event(InputEvent::Composition("shi".into()));
        for key in [LogicalKey::Delete, LogicalKey::Enter] {
            engine.handle_event(InputEvent::Key { key, shift: false });
            assert_eq!(engine.text_edit().unwrap().display(), "你好shi");
            assert!(engine.annotations().is_empty());
        }
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Escape,
            shift: false,
        });
        assert_eq!(engine.text_edit().unwrap().display(), "你好");

        engine.handle_event(InputEvent::Composition("jie".into()));
        engine.handle_event(InputEvent::LeftDown { x: 400, y: 350 });
        assert!(matches!(
            engine.annotations(),
            [Annotation::Text { text, .. }] if text == "你好"
        ));
        assert!(engine.text_edit().unwrap().display().is_empty());
    }

    #[test]
    fn typing_without_text_edit_never_creates_annotations() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        engine.handle_event(InputEvent::Text("abc".into()));
        engine.handle_event(InputEvent::Composition("ni".into()));
        assert!(engine.annotations().is_empty());
    }

    #[test]
    fn enabled_tool_draws_and_clamps_inside_selection_and_exits_outside() {
        let mut engine = inline_engine(400, 300);
        drag_selection(&mut engine, (40, 30), (300, 250));
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Arrow));
        // 窄屏横条会换行并贴住选区下缘。从换行横条上方的选区内部拖出,端点仍钳在选区内。
        engine.handle_event(InputEvent::LeftDown { x: 100, y: 150 });
        engine.handle_event(InputEvent::PointerMove { x: 900, y: 900 });
        engine.handle_event(InputEvent::LeftUp { x: 900, y: 900 });
        match &engine.annotations()[0] {
            Annotation::Arrow { to, .. } => {
                assert_eq!((to.x, to.y), (300.0, 250.0));
            }
            other => panic!("expected arrow, got {other:?}"),
        }
        // 选区外按下:退出工具并重新拖选。
        engine.handle_event(InputEvent::LeftDown { x: 5, y: 5 });
        assert_eq!(engine.tool(), None);
        assert_eq!(
            engine.state(),
            &EngineState::Dragging {
                anchor_x: 5,
                anchor_y: 5
            }
        );
        assert!(engine.selection().is_none());
    }

    #[test]
    fn starting_a_new_selection_resets_annotation_session() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Rect));
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 300 });
        engine.handle_event(InputEvent::PointerMove { x: 400, y: 420 });
        engine.handle_event(InputEvent::LeftUp { x: 400, y: 420 });
        assert_eq!(engine.annotations().len(), 1);
        // 选区外重新拖选:旧图元/撤销栈不落到新选区。
        engine.handle_event(InputEvent::LeftDown { x: 10, y: 10 });
        engine.handle_event(InputEvent::PointerMove { x: 300, y: 200 });
        engine.handle_event(InputEvent::LeftUp { x: 300, y: 200 });
        assert!(engine.annotations().is_empty());
        assert_eq!(engine.tool(), None);
        assert!(!engine.more_open());
        assert!(!engine.undo_annotation());
    }

    #[test]
    fn inline_disabled_keeps_selection_move_and_confirm_paths() {
        let mut engine = SelectionEngine::new(
            320,
            200,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        );
        drag(&mut engine, (20, 20), (100, 80));
        engine.handle_event(InputEvent::LeftDown { x: 60, y: 50 });
        assert!(matches!(engine.state(), EngineState::Moving { .. }));
        engine.handle_event(InputEvent::PointerMove { x: 70, y: 55 });
        engine.handle_event(InputEvent::LeftUp { x: 70, y: 55 });
        assert_eq!(engine.state(), &EngineState::Selected);
        assert_eq!(
            engine.selection(),
            Some(PhysicalRect {
                x: 30,
                y: 25,
                width: 81,
                height: 61
            })
        );
        // 工具快捷键在关闭时也不产生图元。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Rect),
            shift: false,
        });
        assert_eq!(engine.tool(), None);
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Undo,
            shift: false,
        });
        assert!(engine.annotations().is_empty());
    }

    /// 顶边重叠回归:横条贴屏幕顶缘(近全屏选区)且「更多」面板因屏高不足
    /// 仍与横条重叠时,点击同时落在面板项与横条按钮上的点必须触发面板动作
    /// (面板绘制在横条之上,命中顺序与绘制顺序一致),而不是底下的横条按钮。
    #[test]
    fn more_panel_wins_hit_test_overlapping_toolbar_button() {
        let mut engine = inline_engine(1920, 125);
        // 选区几乎占满屏幕:下缘放不下,横条按最小重叠翻上缘并被钳到 y=0。
        // 屏高不足以把「更多」面板下移到横条之下,重叠保留,命中必须让面板获胜。
        drag_selection(&mut engine, (0, 20), (1910, 115));
        let toolbar = engine.unified_toolbar().expect("toolbar");
        assert_eq!(toolbar.panel.y, 0, "横条应被钳到屏幕顶缘");
        open_more_panel(&mut engine);
        let (panel, items) = engine.more_panel().expect("more panel");
        assert!(
            items.iter().any(|(_, rect)| {
                toolbar
                    .buttons
                    .iter()
                    .any(|(_, b)| composer::IntRect::intersect(*rect, *b).width > 0)
            }),
            "本场景应存在面板项与横条按钮的几何重叠: {panel:?}"
        );
        // 找一个同时在面板项与横条按钮内的点。
        let (expected, point) = items
            .iter()
            .find_map(|(action, rect)| {
                toolbar.buttons.iter().find_map(|(_, b)| {
                    let hit = composer::IntRect::intersect(*rect, *b);
                    (!hit.is_empty()).then_some((*action, hit.center()))
                })
            })
            .expect("overlapping panel item");
        assert_eq!(
            engine.cursor_for(point.0, point.1),
            CursorHint::Pointer,
            "重叠区光标应为手型"
        );
        engine.handle_event(InputEvent::PointerMove {
            x: point.0,
            y: point.1,
        });
        engine.handle_event(InputEvent::LeftDown {
            x: point.0,
            y: point.1,
        });
        match engine.state {
            EngineState::PressingChrome { action } => assert_eq!(
                action, expected,
                "重叠区点击必须命中可见的面板项,而非底下的横条按钮"
            ),
            other => panic!("应按下面板项进入 PressingChrome,实际 {other:?}"),
        }
    }

    /// 「更多」面板内点工具:立即选中并关闭面板。
    #[test]
    fn more_panel_tool_selection_closes_panel() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        open_more_panel(&mut engine);
        let outcome = click_action(&mut engine, SelectionAction::Tool(AnnotationTool::Mosaic));
        assert_eq!(outcome, EngineOutcome::Redraw);
        assert_eq!(engine.tool(), Some(AnnotationTool::Mosaic));
        assert!(!engine.more_open(), "选工具后「更多」应立即关闭");
    }

    /// 横条/「更多」内部动作(工具/撤销/重做/删除/更多)永不向会话层泄漏
    /// 终态动作。
    #[test]
    fn toolbar_actions_never_leak_to_shell_outcomes() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        open_more_panel(&mut engine);
        let more_actions: Vec<SelectionAction> = engine
            .more_panel()
            .unwrap()
            .1
            .iter()
            .map(|(a, _)| *a)
            .collect();
        for action in more_actions {
            // 贴图/取字/二维码是会话层动作,另有专项测试;这里只验内部动作。
            if matches!(
                action,
                SelectionAction::Pin
                    | SelectionAction::Ocr
                    | SelectionAction::Qr
                    | SelectionAction::Copy
                    | SelectionAction::Save
                    | SelectionAction::QuickSave
                    | SelectionAction::Cancel
                    | SelectionAction::LongCapture
                    | SelectionAction::Recording
            ) {
                continue;
            }
            // 内部动作可能收起面板(选工具/再点更多):每次点击前确保展开,
            // 并用新鲜几何定位按钮。
            open_more_panel(&mut engine);
            let (_, items) = engine.more_panel().unwrap();
            let (_, rect) = items
                .into_iter()
                .find(|(candidate, _)| *candidate == action)
                .expect("more item present");
            let (cx, cy) = rect.center();
            assert_eq!(
                engine.handle_event(InputEvent::LeftDown { x: cx, y: cy }),
                EngineOutcome::Redraw
            );
            assert_eq!(
                engine.handle_event(InputEvent::LeftUp { x: cx, y: cy }),
                EngineOutcome::Redraw
            );
        }
        let bar_actions: Vec<SelectionAction> = engine
            .unified_toolbar()
            .unwrap()
            .buttons
            .iter()
            .map(|(a, _)| *a)
            .collect();
        for action in bar_actions {
            // 复制/保存/快存/取消是会话层动作(取消=Cancelled),另有专项测试。
            if matches!(
                action,
                SelectionAction::Copy
                    | SelectionAction::Save
                    | SelectionAction::QuickSave
                    | SelectionAction::Cancel
            ) {
                continue;
            }
            let toolbar = engine.unified_toolbar().unwrap();
            let (_, rect) = toolbar
                .buttons
                .into_iter()
                .find(|(candidate, _)| *candidate == action)
                .unwrap();
            let (cx, cy) = rect.center();
            assert_eq!(
                engine.handle_event(InputEvent::LeftDown { x: cx, y: cy }),
                EngineOutcome::Redraw
            );
            assert_eq!(
                engine.handle_event(InputEvent::LeftUp { x: cx, y: cy }),
                EngineOutcome::Redraw
            );
        }
        // 内部动作不改变终态语义:Enter 仍确认选区。
        assert!(matches!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false
            }),
            EngineOutcome::Confirmed(_)
        ));
    }

    /// 「更多」展开时其动作项可命中并产出对应动作(贴图/取字交回壳)。
    #[test]
    fn more_panel_pin_and_ocr_emit_shell_actions() {
        let mut engine = inline_engine(800, 600);
        drag_selection(&mut engine, (40, 30), (760, 560));
        open_more_panel(&mut engine);
        let (_, items) = engine.more_panel().unwrap();
        let (_, rect) = items
            .into_iter()
            .find(|(action, _)| *action == SelectionAction::Pin)
            .expect("pin item");
        let (cx, cy) = rect.center();
        engine.handle_event(InputEvent::LeftDown { x: cx, y: cy });
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: cx, y: cy }),
            EngineOutcome::Action(SelectionAction::Pin)
        );
    }
    fn listed_window(
        id: &str,
        title: &str,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> ListedWindow {
        ListedWindow {
            id: id.into(),
            app_name: "App".into(),
            title: title.into(),
            pid: 10,
            x,
            y,
            width,
            height,
            monitor_id: "display-1".into(),
            monitor_label: "Display 1".into(),
            logical_bounds: None,
            visible: true,
            owner_is_self: false,
        }
    }

    #[test]
    fn workspace_request_from_listed_on_monitor_projects_cg_logical_windows_without_dpi_overlap() {
        let primary = MonitorGeom {
            id: "display-1".into(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 1440,
            logical_height: 900,
            physical_x: 0,
            physical_y: 0,
            physical_width: 2880,
            physical_height: 1800,
            scale: 2.0,
        };
        let mut on_secondary = listed_window("sec", "", 1540, -130, 800, 600);
        on_secondary.app_name = "Finder".into();
        on_secondary.monitor_id = "display-2".into();
        on_secondary.monitor_label = "Display 2".into();
        on_secondary.logical_bounds = Some(crate::capture::geometry::LogicalRect {
            x: 1540.0,
            y: -130.0,
            width: 800.0,
            height: 600.0,
        });
        let mut on_primary = listed_window("pri", "Notes", 200, 100, 1200, 800);
        on_primary.logical_bounds = Some(crate::capture::geometry::LogicalRect {
            x: 100.0,
            y: 50.0,
            width: 600.0,
            height: 400.0,
        });
        let request = WorkspaceRequest::from_listed_on_monitor(
            WorkspaceMode::Window,
            &[on_secondary, on_primary],
            &primary,
            (2880, 1800),
        );
        // 保留全部显示器窗口：副屏窗口 rect = None，主屏窗口按 CG 顶原点精准投影。
        assert_eq!(request.windows.len(), 2);
        assert_eq!(request.windows[0].id, "sec");
        assert_eq!(request.windows[0].app_name, "Finder");
        assert_eq!(request.windows[0].monitor_label, "Display 2");
        assert_eq!(request.windows[0].rect, None);
        assert_eq!(request.windows[1].id, "pri");
        assert_eq!(
            request.windows[1].rect,
            Some(PhysicalRect {
                x: 200,
                y: 100,
                width: 1200,
                height: 800,
            })
        );
    }

    #[test]
    fn workspace_request_maps_and_clips_listed_windows_to_frame() {
        let listed = vec![
            listed_window("front", "Front", -100, -50, 200, 100),
            listed_window("off-screen", "Off", -500, -500, 10, 10),
            listed_window("right", "Right", 150, 100, 200, 100),
        ];
        let request = WorkspaceRequest::from_listed(
            WorkspaceMode::Window,
            &listed,
            (-100, -50),
            (300, 200),
        );
        assert_eq!(request.mode, WorkspaceMode::Window);
        // 全部窗口均保留，跨屏窗口 rect = None，越界窗口按帧右/下边界裁剪。
        assert_eq!(request.windows.len(), 3);
        assert_eq!(request.windows[0].id, "front");
        assert_eq!(
            request.windows[0].rect,
            Some(PhysicalRect {
                x: 0,
                y: 0,
                width: 200,
                height: 100
            })
        );
        assert_eq!(request.windows[1].id, "off-screen");
        assert_eq!(request.windows[1].rect, None);
        assert_eq!(request.windows[2].id, "right");
        assert_eq!(
            request.windows[2].rect,
            Some(PhysicalRect {
                x: 250,
                y: 150,
                width: 50,
                height: 50
            })
        );
    }

    #[test]
    fn window_workspace_selects_topmost_cycles_overlaps_and_locks_on_click() {
        let listed = vec![
            listed_window("top", "Top", 20, 20, 120, 80),
            listed_window("under", "Under", 0, 0, 300, 180),
        ];
        let request =
            WorkspaceRequest::from_listed(WorkspaceMode::Window, &listed, (0, 0), (800, 600));
        let mut engine =
            SelectionEngine::new(800, 600, FeatureFlags::default()).with_workspace(request);
        engine.set_test_clock_ms(1000);
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        assert_eq!(engine.workspace_hovered(), Some(0));
        assert_eq!(engine.overlap_stack_under_cursor(), Some((1, 2)));
        assert_eq!(
            engine.snap_highlight(),
            Some(PhysicalRect {
                x: 20,
                y: 20,
                width: 120,
                height: 80
            })
        );
        // 滚轮向下穿透到下层窗口，向上回到最上层；Tab / Shift+Tab 循环穿透。
        engine.handle_event(InputEvent::Wheel { delta: -1 });
        assert_eq!(engine.workspace_hovered(), Some(1));
        assert_eq!(engine.overlap_stack_under_cursor(), Some((2, 2)));
        engine.handle_event(InputEvent::Wheel { delta: 1 });
        assert_eq!(engine.workspace_hovered(), Some(0));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tab,
            shift: false,
        });
        assert_eq!(engine.workspace_hovered(), Some(1));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tab,
            shift: true,
        });
        assert_eq!(engine.workspace_hovered(), Some(0));

        // 滚轮切到下层窗口 1 后原地单击，应锁定窗口 1 而不是跳回顶层窗口 0！
        engine.handle_event(InputEvent::Wheel { delta: -1 });
        assert_eq!(engine.workspace_hovered(), Some(1));
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 50, y: 40 }),
            EngineOutcome::Redraw
        );
        assert_eq!(*engine.window_sub_state(), WindowSubState::Locked(1));

        // 慢速（>380ms）再次点击窗口 1 的独占区保持锁定，不直接退出；
        // 快速（<=380ms & <=6px）双击直进预览！
        engine.set_test_clock_ms(1600);
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 120 });
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 200, y: 120 }),
            EngineOutcome::Redraw
        );
        assert_eq!(*engine.window_sub_state(), WindowSubState::Locked(1));

        engine.set_test_clock_ms(1850);
        engine.handle_event(InputEvent::LeftDown { x: 202, y: 122 });
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 202, y: 122 }),
            EngineOutcome::WindowSelected(1)
        );
        assert_eq!(
            engine.take_window_action(),
            Some(WindowAction {
                index: 1,
                exit: WindowExit::Preview,
                include_shadow: true,
            })
        );

        // 锁定态按 Esc 分层退回 Hover，再按 Esc 取消会话。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(*engine.window_sub_state(), WindowSubState::Hover);

        // Hover 态按 Enter 直接进入预览，右键直接快速复制。
        engine.handle_event(InputEvent::PointerMove { x: 50, y: 40 });
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false
            }),
            EngineOutcome::WindowSelected(0)
        );
        assert_eq!(
            engine.take_window_action(),
            Some(WindowAction {
                index: 0,
                exit: WindowExit::Preview,
                include_shadow: true,
            })
        );
        assert_eq!(
            engine.handle_event(InputEvent::RightDown { x: 50, y: 40 }),
            EngineOutcome::WindowSelected(0)
        );
        assert_eq!(
            engine.take_window_action(),
            Some(WindowAction {
                index: 0,
                exit: WindowExit::Copy,
                include_shadow: true,
            })
        );
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false
            }),
            EngineOutcome::Cancelled
        );
    }

    #[test]
    fn window_workspace_locked_action_bar_exits_and_shadow_toggle() {
        let listed = vec![
            listed_window("a", "Editor", 120, 100, 420, 260),
            listed_window("b", "Terminal", 600, 120, 240, 200),
        ];
        let request =
            WorkspaceRequest::from_listed(WorkspaceMode::Window, &listed, (0, 0), (1000, 700));
        let mut engine =
            SelectionEngine::new(1000, 700, FeatureFlags::default()).with_workspace(request);
        engine.set_test_clock_ms(1000);
        // 单击锁定窗口 0
        engine.handle_event(InputEvent::PointerMove { x: 200, y: 180 });
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 180 });
        engine.handle_event(InputEvent::LeftUp { x: 200, y: 180 });
        assert_eq!(*engine.window_sub_state(), WindowSubState::Locked(0));

        // 锁定态点击另一窗口立即切换锁定目标，再切回窗口 0
        engine.set_test_clock_ms(2000);
        engine.handle_event(InputEvent::LeftDown { x: 650, y: 180 });
        engine.handle_event(InputEvent::LeftUp { x: 650, y: 180 });
        assert_eq!(*engine.window_sub_state(), WindowSubState::Locked(1));
        engine.set_test_clock_ms(3000);
        engine.handle_event(InputEvent::LeftDown { x: 200, y: 180 });
        engine.handle_event(InputEvent::LeftUp { x: 200, y: 180 });
        assert_eq!(*engine.window_sub_state(), WindowSubState::Locked(0));

        // S 快捷键切换阴影并产出回调事件
        assert!(engine.window_shadow());
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Tool(AnnotationTool::Spotlight),
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert!(!engine.window_shadow());
        assert_eq!(engine.take_window_shadow_change(), Some(false));

        // 逐一验证锁定动作条 7 个按钮（6 出口 + 阴影开关）
        let hud = composer::window_hud(engine.metrics(), engine.size(), engine.window_shadow(), true);
        let rect = engine.workspace_windows()[0].rect.unwrap();
        let bar = composer::window_action_bar(
            engine.metrics(),
            rect,
            engine.size(),
            engine.flags(),
            engine.window_shadow(),
            Some(hud.panel),
        );
        let click_bar = |engine: &mut SelectionEngine, target: WindowBarButton| -> EngineOutcome {
            let (_, btn_rect) = bar
                .buttons
                .iter()
                .copied()
                .find(|(b, _)| *b == target)
                .expect("bar button");
            let (cx, cy) = btn_rect.center();
            engine.handle_event(InputEvent::LeftDown { x: cx, y: cy });
            engine.handle_event(InputEvent::LeftUp { x: cx, y: cy })
        };
        assert_eq!(click_bar(&mut engine, WindowBarButton::ShadowToggle), EngineOutcome::Redraw);
        assert!(engine.window_shadow());
        assert_eq!(engine.take_window_shadow_change(), Some(true));

        for (btn, expected_exit) in [
            (WindowBarButton::Copy, WindowExit::Copy),
            (WindowBarButton::Save, WindowExit::Save),
            (WindowBarButton::Pin, WindowExit::Pin),
            (WindowBarButton::Preview, WindowExit::Preview),
            (WindowBarButton::Ocr, WindowExit::Ocr),
            (WindowBarButton::Qr, WindowExit::Qr),
        ] {
            assert_eq!(click_bar(&mut engine, btn), EngineOutcome::WindowSelected(0));
            assert_eq!(
                engine.take_window_action(),
                Some(WindowAction {
                    index: 0,
                    exit: expected_exit,
                    include_shadow: true,
                })
            );
        }

        // 快捷键直出：Cmd/Ctrl+C / Cmd/Ctrl+S / P
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyAction,
                shift: false,
            }),
            EngineOutcome::WindowSelected(0)
        );
        assert_eq!(engine.take_window_action().unwrap().exit, WindowExit::Copy);
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: false,
            }),
            EngineOutcome::WindowSelected(0)
        );
        assert_eq!(engine.take_window_action().unwrap().exit, WindowExit::Save);
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Mode(ToolMode::Pen),
                shift: false,
            }),
            EngineOutcome::WindowSelected(0)
        );
        assert_eq!(engine.take_window_action().unwrap().exit, WindowExit::Pin);
    }

    #[test]
    fn window_workspace_picker_fuzzy_search_focus_isolation_and_cross_screen() {
        let mut w_main = listed_window("main-code", "composer.rs — Cropmark", 80, 60, 500, 340);
        w_main.app_name = "VS Code".into();
        w_main.monitor_label = "Display 1".into();
        let mut w_cross = listed_window("sec-finder", "Downloads", 2400, 100, 900, 640);
        w_cross.app_name = "Finder".into();
        w_cross.monitor_id = "display-2".into();
        w_cross.monitor_label = "Display 2".into();
        let mut w_cjk = listed_window("sec-notes", "会议纪要", 2400, 300, 640, 480);
        w_cjk.app_name = "备忘录".into();
        w_cjk.monitor_id = "display-2".into();
        w_cjk.monitor_label = "Display 2".into();

        let request = WorkspaceRequest::from_listed(
            WorkspaceMode::Window,
            &[w_main, w_cross, w_cjk],
            (0, 0),
            (1280, 800),
        );
        let mut engine =
            SelectionEngine::new(1280, 800, FeatureFlags::default()).with_workspace(request);
        assert!(!engine.accepts_text_input());
        assert_eq!(engine.text_caret(), None);

        // Cmd/Ctrl+K 打开速搜抽屉：启用文本输入与搜索光标定位
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::WindowPicker,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert!(engine.picker_open());
        assert!(engine.accepts_text_input());
        assert!(engine.text_caret().is_some());
        assert_eq!(engine.picker_filtered_indices(), vec![0, 1, 2]);
        // 第 0 项在当前屏内，背景聚光灯联动高亮第 0 项
        assert_eq!(engine.workspace_hovered(), Some(0));

        // 焦点隔离：在抽屉内按 S / P / Space 不切换阴影、不贴图、不离开窗口模式
        assert!(engine.window_shadow());
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Spotlight),
            shift: false,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Mode(ToolMode::Pen),
            shift: false,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Space,
            shift: false,
        });
        assert!(engine.window_shadow());
        assert_eq!(engine.workspace_mode(), WorkspaceMode::Window);
        assert!(engine.picker_open());

        // IME 组合期间按 Esc 只清组合串，不关闭抽屉
        engine.handle_event(InputEvent::Composition("huiyi".into()));
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert!(engine.picker_open());

        // 中文模糊搜索命中跨屏备忘录
        engine.handle_event(InputEvent::Text("纪要".into()));
        assert_eq!(engine.picker_filtered_indices(), vec![2]);
        assert_eq!(engine.workspace_hovered(), None); // 跨屏窗无当前屏聚光灯矩形
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyAction,
                shift: false,
            }),
            EngineOutcome::WindowSelected(2)
        );
        assert_eq!(
            engine.take_window_action(),
            Some(WindowAction {
                index: 2,
                exit: WindowExit::Copy,
                include_shadow: true,
            })
        );

        // 退格清空后不区分大小写搜索 Finder，按 Enter 直接抓取预览
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Delete,
            shift: false,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Delete,
            shift: false,
        });
        assert_eq!(engine.picker_filtered_indices(), vec![0, 1, 2]);
        engine.handle_event(InputEvent::Text("FINDER".into()));
        assert_eq!(engine.picker_filtered_indices(), vec![1]);
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Enter,
                shift: false,
            }),
            EngineOutcome::WindowSelected(1)
        );
        assert_eq!(
            engine.take_window_action(),
            Some(WindowAction {
                index: 1,
                exit: WindowExit::Preview,
                include_shadow: true,
            })
        );

        // Esc 先关闭抽屉回到 Hover，不退出会话
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert!(!engine.picker_open());
        assert!(!engine.accepts_text_input());
        assert_eq!(*engine.window_sub_state(), WindowSubState::Hover);
    }

    #[test]
    fn space_switches_region_and_window_bidirectionally_and_gates_special_modes() {
        let mut engine = SelectionEngine::new(800, 600, FeatureFlags::default());
        assert_eq!(engine.workspace_mode(), WorkspaceMode::Region);
        assert!(!engine.take_pending_windows_load());

        // 区域空闲态按 Space 无缝切入窗口模式，首次触发懒加载
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Space,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.workspace_mode(), WorkspaceMode::Window);
        assert!(engine.take_pending_windows_load());
        let listed = vec![listed_window("w1", "Notes", 40, 40, 200, 160)];
        let req = WorkspaceRequest::from_listed(WorkspaceMode::Window, &listed, (0, 0), (800, 600));
        engine.set_workspace_windows(req.windows);
        engine.handle_event(InputEvent::PointerMove { x: 100, y: 100 });
        assert_eq!(engine.workspace_hovered(), Some(0));

        // 窗口锁定态按 Space 不切回区域
        engine.handle_event(InputEvent::LeftDown { x: 100, y: 100 });
        engine.handle_event(InputEvent::LeftUp { x: 100, y: 100 });
        assert_eq!(*engine.window_sub_state(), WindowSubState::Locked(0));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Space,
            shift: false,
        });
        assert_eq!(engine.workspace_mode(), WorkspaceMode::Window);

        // Esc 解锁回到 Hover 后按 Space 切回区域，再次按 Space 切回窗口不重复懒加载
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Escape,
            shift: false,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Space,
            shift: false,
        });
        assert_eq!(engine.workspace_mode(), WorkspaceMode::Region);
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Space,
            shift: false,
        });
        assert_eq!(engine.workspace_mode(), WorkspaceMode::Window);
        assert!(!engine.take_pending_windows_load());

        // 区域已拖出选区时按 Space 不切入窗口模式
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Space,
            shift: false,
        });
        drag(&mut engine, (20, 20), (160, 140));
        assert!(engine.selection().is_some());
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Space,
            shift: false,
        });
        assert_eq!(engine.workspace_mode(), WorkspaceMode::Region);

        // 录屏与长截图模式禁止 Space 切换
        let mut recording = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                recording: true,
                recording_entry: true,
                ..FeatureFlags::default()
            },
        )
        .with_workspace(WorkspaceRequest::recording());
        recording.handle_event(InputEvent::Key {
            key: LogicalKey::Space,
            shift: false,
        });
        assert_eq!(recording.workspace_mode(), WorkspaceMode::Recording);

        let mut long_cap = SelectionEngine::new(
            800,
            600,
            FeatureFlags {
                long_capture: true,
                inline_annotation: false,
                toolbar_copy: false,
                toolbar_save: false,
                ..FeatureFlags::default()
            },
        );
        long_cap.handle_event(InputEvent::Key {
            key: LogicalKey::Space,
            shift: false,
        });
        assert_eq!(long_cap.workspace_mode(), WorkspaceMode::Region);
    }

    #[test]
    fn window_workspace_does_not_select_after_dragging_off_window() {
        let listed = vec![listed_window("top", "Top", 20, 20, 120, 80)];
        let request =
            WorkspaceRequest::from_listed(WorkspaceMode::Window, &listed, (0, 0), (320, 200));
        let mut engine =
            SelectionEngine::new(320, 200, FeatureFlags::default()).with_workspace(request);
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 40 });
        engine.handle_event(InputEvent::PointerMove { x: 250, y: 160 });
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 250, y: 160 }),
            EngineOutcome::Redraw
        );
        assert_eq!(*engine.window_sub_state(), WindowSubState::Hover);
        assert!(engine.selection().is_none());
    }

    #[test]
    fn fullscreen_workspace_is_fixed_and_shows_workspace_action_bar() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default())
            .with_workspace(WorkspaceRequest::fullscreen());
        let full = PhysicalRect {
            x: 0,
            y: 0,
            width: 320,
            height: 200,
        };
        assert_eq!(engine.workspace_mode(), WorkspaceMode::Fullscreen);
        assert!(WorkspaceMode::Recording.is_region());
        assert!(!WorkspaceMode::Recording.is_fixed());
        assert!(engine.workspace_fixed());
        assert_eq!(engine.selection(), Some(full));
        assert_eq!(*engine.state(), EngineState::Selected);
        assert!(engine.scene().toolbar_visible);
        let buttons = composer::toolbar_buttons(engine.flags(), false);
        assert!(buttons.contains(&SelectionAction::Ocr));
        assert!(buttons.contains(&SelectionAction::Qr));
        // 整帧选区不可拖移/缩放:选区外按下也不会重开拖选。
        engine.handle_event(InputEvent::LeftDown { x: 160, y: 100 });
        engine.handle_event(InputEvent::PointerMove { x: 300, y: 180 });
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: 300, y: 180 }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.selection(), Some(full));
        // 方向键微调同样不移动整帧。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::ArrowRight,
            shift: false,
        });
        assert_eq!(engine.selection(), Some(full));
        // Esc 仍是取消。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false
            }),
            EngineOutcome::Cancelled
        );
    }

    #[test]
    fn linux_evdev_keys_map_to_shared_logical_keys() {
        assert_eq!(
            logical_key_from_evdev(1),
            Some(LogicalKey::Escape)
        );
        assert_eq!(logical_key_from_evdev(28), Some(LogicalKey::Enter));
        assert_eq!(
            logical_key_from_evdev(35),
            Some(LogicalKey::Tool(AnnotationTool::Highlighter))
        );
        assert_eq!(
            logical_key_from_evdev(48),
            Some(LogicalKey::Mode(ToolMode::Blur))
        );
        assert_eq!(logical_key_from_evdev(999), None);
        assert_eq!(evdev_text(30, false), Some('a'));
        assert_eq!(evdev_text(30, true), Some('A'));
        assert_eq!(evdev_text(2, true), Some('!'));
        assert_eq!(evdev_text(57, false), Some(' '));
        assert_eq!(evdev_text(1, false), None);
    }

    #[test]
    fn scene_exposes_snap_kind_for_control_window_and_window_workspace() {
        #[derive(Debug)]
        struct StubProvider;
        impl SnapProvider for StubProvider {
            fn capability(&self) -> SnapCapability {
                SnapCapability::Full
            }
            fn hit(&self, _context: SnapContext, _x: i32, _y: i32) -> SnapStack {
                SnapStack::empty()
            }
        }
        static PROVIDER: StubProvider = StubProvider;

        let mut engine = SelectionEngine::new(400, 300, FeatureFlags::default()).with_snap(
            &PROVIDER,
            SnapContext::new((0, 0), (0, 0), 1.0),
        );
        engine.handle_event(InputEvent::PointerMove { x: 100, y: 100 });
        let req = engine.take_snap_request().expect("snap request");
        let stack = SnapStack::new(vec![
            crate::capture::snap::SnapHit {
                kind: SnapKind::Control,
                rect: crate::capture::snap::SnapRect::new(80, 80, 60, 40),
                label: Some("Button".into()),
            },
            crate::capture::snap::SnapHit {
                kind: SnapKind::Window,
                rect: crate::capture::snap::SnapRect::new(20, 20, 300, 200),
                label: Some("Window".into()),
            },
        ]);
        assert!(engine.apply_snap_result(SnapResult {
            generation: req.generation,
            cursor: req.cursor,
            stack,
        }));
        assert_eq!(engine.scene().snap_kind, Some(SnapKind::Control));
        engine.handle_event(InputEvent::Wheel { delta: 1 });
        assert_eq!(engine.scene().snap_kind, Some(SnapKind::Window));

        // Window workspace mode reports SnapKind::Window while hovering a listed window.
        let listed = vec![listed_window("top", "Top", 20, 20, 120, 80)];
        let request =
            WorkspaceRequest::from_listed(WorkspaceMode::Window, &listed, (0, 0), (320, 200));
        let mut ws = SelectionEngine::new(320, 200, FeatureFlags::default()).with_workspace(request);
        assert_eq!(ws.scene().snap_kind, None);
        ws.handle_event(InputEvent::PointerMove { x: 40, y: 40 });
        assert_eq!(ws.scene().snap_kind, Some(SnapKind::Window));
    }

    #[test]
    fn seed_cursor_illuminates_window_spotlight_on_first_frame() {
        let listed = vec![
            listed_window("top", "Top", 20, 20, 120, 80),
            listed_window("bottom", "Bottom", 10, 10, 240, 180),
        ];
        let request =
            WorkspaceRequest::from_listed(WorkspaceMode::Window, &listed, (0, 0), (320, 200));
        let mut engine =
            SelectionEngine::new(320, 200, FeatureFlags::default()).with_workspace(request);
        assert_eq!(engine.workspace_hovered(), None);
        engine.seed_cursor(60, 50);
        assert_eq!(engine.workspace_hovered(), Some(0));
        engine.seed_cursor(200, 150);
        assert_eq!(engine.workspace_hovered(), Some(1));
        engine.seed_cursor(300, 190);
        assert_eq!(engine.workspace_hovered(), None);
    }

    #[test]
    fn overlap_cycle_tolerates_micro_jitter_before_resetting_to_top_window() {
        let listed = vec![
            listed_window("top", "Top", 20, 20, 160, 120),
            listed_window("bottom", "Bottom", 10, 10, 260, 180),
        ];
        let request =
            WorkspaceRequest::from_listed(WorkspaceMode::Window, &listed, (0, 0), (320, 200));
        let mut engine =
            SelectionEngine::new(320, 200, FeatureFlags::default()).with_workspace(request);
        engine.handle_event(InputEvent::PointerMove { x: 80, y: 70 });
        assert_eq!(engine.workspace_hovered(), Some(0));
        // 滚轮向下穿透到底层窗口。
        engine.handle_event(InputEvent::Wheel { delta: -1 });
        assert_eq!(engine.workspace_hovered(), Some(1));
        // 阈值内的 1-3px 手抖不弹回顶窗。
        engine.handle_event(InputEvent::PointerMove {
            x: 80 + SNAP_DRAG_THRESHOLD,
            y: 70 - SNAP_DRAG_THRESHOLD,
        });
        assert_eq!(engine.workspace_hovered(), Some(1));
        // 越过死区阈值后恢复最上层窗口命中。
        engine.handle_event(InputEvent::PointerMove {
            x: 80 + SNAP_DRAG_THRESHOLD + 2,
            y: 70,
        });
        assert_eq!(engine.workspace_hovered(), Some(0));
    }

    #[test]
    fn active_text_accessors_cover_both_annotation_text_and_window_picker() {
        let listed = vec![listed_window("a", "Editor", 20, 20, 200, 140)];
        let request =
            WorkspaceRequest::from_listed(WorkspaceMode::Window, &listed, (0, 0), (640, 480));
        let mut engine =
            SelectionEngine::new(640, 480, FeatureFlags::default()).with_workspace(request);
        assert!(!engine.accepts_text_input());
        assert_eq!(engine.committed_text(), None);
        assert_eq!(engine.preedit_text(), None);

        engine.handle_event(InputEvent::Key {
            key: LogicalKey::WindowPicker,
            shift: false,
        });
        assert!(engine.accepts_text_input());
        engine.handle_event(InputEvent::Text("你好".into()));
        engine.handle_event(InputEvent::Composition("shijie".into()));
        assert_eq!(engine.committed_text(), Some("你好"));
        assert_eq!(engine.preedit_text(), Some("shijie"));
        assert!(engine.text_caret().is_some());
        assert!(engine.active_text_line_height() >= 12.0);
    }

    #[test]
    fn region_and_fullscreen_selected_support_copy_and_save_shortcuts() {
        let mut engine = new_engine();
        // Idle 态尚无选区时忽略 Ctrl/Cmd+C 与 Ctrl/Cmd+S。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyAction,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: false
            }),
            EngineOutcome::Redraw
        );

        // Region Selected 态响应复制与保存。
        drag(&mut engine, (20, 20), (140, 100));
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyAction,
                shift: false
            }),
            EngineOutcome::Action(SelectionAction::Copy)
        );
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: false
            }),
            EngineOutcome::Action(SelectionAction::Save)
        );

        // 右键菜单打开时不触发 Selected 快捷直出。
        engine.handle_event(InputEvent::RightDown { x: 60, y: 50 });
        assert_eq!(engine.state(), &EngineState::Menu);
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyAction,
                shift: false
            }),
            EngineOutcome::Redraw
        );

        // Fullscreen 工作区默认 Selected 态同样支持复制与保存。
        let mut fs = SelectionEngine::new(320, 200, FeatureFlags::default())
            .with_workspace(WorkspaceRequest::fullscreen());
        assert_eq!(
            fs.handle_event(InputEvent::Key {
                key: LogicalKey::CopyAction,
                shift: false
            }),
            EngineOutcome::Action(SelectionAction::Copy)
        );
        assert_eq!(
            fs.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: false
            }),
            EngineOutcome::Action(SelectionAction::Save)
        );
    }

    #[test]
    fn c_key_picks_color_only_when_magnifier_visible_and_switches_bubble_in_selected() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default());
        // 光标尚未有效时放大镜不可见，不触发取色。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyColor,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        // Idle 态且放大镜可见时按 C 取色。
        engine.handle_event(InputEvent::PointerMove { x: 60, y: 60 });
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyColor,
                shift: false
            }),
            EngineOutcome::Action(SelectionAction::CopyColor)
        );
        // 拖出选区进入 Selected 后，按 C 切换 Bubble 工具而不再误触发取色。
        drag(&mut engine, (20, 20), (140, 100));
        assert_eq!(engine.state(), &EngineState::Selected);
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyColor,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.tool(), Some(AnnotationTool::Bubble));
        // 再按一次 C 取消 Bubble 工具。
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyColor,
                shift: false
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.tool(), None);
        // 菜单打开时按 C 不触发取色。
        engine.handle_event(InputEvent::RightDown { x: 80, y: 60 });
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyColor,
                shift: false
            }),
            EngineOutcome::Redraw
        );
    }

    #[test]
    fn magnifier_color_format_cycles_via_f_and_idle_tab() {
        let mut engine = new_engine();
        assert_eq!(engine.color_format(), ColorFormat::Hex);
        engine.handle_event(InputEvent::PointerMove { x: 80, y: 80 });
        // F 键在 Hex -> Rgb -> Hsl -> Hex 循环。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::CycleColorFormat,
            shift: false,
        });
        assert_eq!(engine.color_format(), ColorFormat::Rgb);
        assert_eq!(engine.scene().color_format, ColorFormat::Rgb);
        // 空闲态 Tab 同样循环切换。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tab,
            shift: false,
        });
        assert_eq!(engine.color_format(), ColorFormat::Hsl);
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::CycleColorFormat,
            shift: false,
        });
        assert_eq!(engine.color_format(), ColorFormat::Hex);
        // 选区确定后（放大镜隐藏）F/Tab 不再静默切换格式。
        drag(&mut engine, (20, 20), (120, 100));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::CycleColorFormat,
            shift: false,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tab,
            shift: false,
        });
        assert_eq!(engine.color_format(), ColorFormat::Hex);
    }

    #[test]
    fn shift_locks_square_during_drag_and_aspect_ratio_during_corner_adjust() {
        let mut engine = new_engine();
        engine.handle_event(InputEvent::ModifiersChanged {
            shift: true,
            ctrl: false,
            alt: false,
        });
        engine.handle_event(InputEvent::LeftDown { x: 40, y: 30 });
        engine.handle_event(InputEvent::PointerMove { x: 130, y: 70 });
        let locked = engine.selection().expect("square during shift drag");
        assert_eq!(locked.width, locked.height);
        assert_eq!(locked.width, 91);
        engine.handle_event(InputEvent::LeftUp { x: 130, y: 70 });
        assert_eq!(engine.selection(), Some(locked));

        // 创建 2:1 矩形后按住 Shift 拖右下角，保持 2:1 纵横比。
        let mut engine = new_engine();
        drag(&mut engine, (20, 20), (119, 69)); // 100 x 50 (2:1)
        let origin = engine.selection().unwrap();
        assert_eq!((origin.width, origin.height), (100, 50));
        engine.handle_event(InputEvent::ModifiersChanged {
            shift: true,
            ctrl: false,
            alt: false,
        });
        engine.handle_event(InputEvent::LeftDown { x: 119, y: 69 });
        engine.handle_event(InputEvent::PointerMove { x: 219, y: 90 });
        let resized = engine.selection().unwrap();
        assert_eq!((resized.x, resized.y), (20, 20));
        assert_eq!(resized.width, 200);
        assert_eq!(resized.height, 100);
        engine.handle_event(InputEvent::LeftUp { x: 219, y: 90 });
    }

    #[test]
    fn ctrl_and_alt_arrows_step_resize_selection_boundary() {
        let mut engine = new_engine();
        drag(&mut engine, (20, 20), (119, 79)); // 100 x 60
        let before = engine.selection().unwrap();
        // Ctrl + Right 增加宽度 1px；Ctrl + Shift + Down 增加高度 10px。
        engine.handle_event(InputEvent::ModifiersChanged {
            shift: false,
            ctrl: true,
            alt: false,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::ArrowRight,
            shift: false,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::ArrowDown,
            shift: true,
        });
        let after = engine.selection().unwrap();
        assert_eq!((after.x, after.y), (before.x, before.y));
        assert_eq!(after.width, before.width + 1);
        assert_eq!(after.height, before.height + 10);

        // Alt + Left 收缩宽度 10px（带 Shift），且下限钳制在 MIN_SELECTION_SIZE。
        engine.handle_event(InputEvent::ModifiersChanged {
            shift: true,
            ctrl: false,
            alt: true,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::ArrowLeft,
            shift: true,
        });
        assert_eq!(engine.selection().unwrap().width, before.width - 9);
        for _ in 0..20 {
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::ArrowLeft,
                shift: true,
            });
        }
        assert_eq!(engine.selection().unwrap().width, MIN_SELECTION_SIZE);
    }

    #[test]
    fn inline_text_edit_supports_cursor_movement_home_end_multiline_and_utf8_backspace() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default())
            .with_annotation_options(AnnotationOptions {
                text_input: true,
                ..AnnotationOptions::default()
            });
        drag(&mut engine, (10, 10), (300, 180));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Text),
            shift: false,
        });
        engine.handle_event(InputEvent::LeftDown { x: 40, y: 40 });
        engine.handle_event(InputEvent::LeftUp { x: 40, y: 40 });

        engine.handle_event(InputEvent::Text("你好世界".into()));
        assert_eq!(engine.text_edit().unwrap().text, "你好世界");
        assert_eq!(engine.text_edit().unwrap().cursor, "你好世界".len());

        // 向左移动 2 个汉字并在中间插入文本。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::ArrowLeft,
            shift: false,
        });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::ArrowLeft,
            shift: false,
        });
        engine.handle_event(InputEvent::Text("，".into()));
        assert_eq!(engine.text_edit().unwrap().text, "你好，世界");

        // 光标前删仅删除刚插入的逗号。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Delete,
            shift: false,
        });
        assert_eq!(engine.text_edit().unwrap().text, "你好世界");

        // Home / End 移动到行首行尾并验证 Shift+Enter 多行换行与光标 Y 下移。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Home,
            shift: false,
        });
        assert_eq!(engine.text_edit().unwrap().cursor, 0);
        engine.handle_event(InputEvent::Text(">".into()));
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::End,
            shift: false,
        });
        assert_eq!(engine.text_edit().unwrap().cursor, ">你好世界".len());
        let caret_line0 = engine.text_caret().unwrap();
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Enter,
            shift: true,
        });
        engine.handle_event(InputEvent::Text("第二行".into()));
        let caret_line1 = engine.text_caret().unwrap();
        assert!(caret_line1.1 > caret_line0.1, "Shift+Enter must move caret to next line");
        // 在第二行按 Home 仅回到第二行行首，而非第一行行首。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Home,
            shift: false,
        });
        assert_eq!(engine.text_edit().unwrap().cursor, ">你好世界\n".len());
        // Enter 提交多行文本图元。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Enter,
            shift: false,
        });
        assert!(engine.text_edit().is_none());
        assert!(matches!(
            engine.annotations().last(),
            Some(Annotation::Text { text, .. }) if text == ">你好世界\n第二行"
        ));
    }

    #[test]
    fn number_value_style_chip_is_read_only_arrow_and_swallows_clicks() {
        let mut engine = SelectionEngine::new(640, 320, FeatureFlags::default());
        drag(&mut engine, (60, 40), (360, 180));
        let initial_selection = engine.selection().expect("selection");
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Tool(AnnotationTool::Number),
            shift: false,
        });
        assert_eq!(engine.tool(), Some(AnnotationTool::Number));

        let toolbar = engine.unified_toolbar().expect("toolbar");
        let strip = composer::style_strip(
            engine.metrics(),
            toolbar.panel,
            initial_selection,
            engine.size(),
            AnnotationTool::Number,
        )
        .expect("number style strip");

        let value_rect = strip
            .chips
            .iter()
            .find(|(chip, _)| matches!(chip, composer::StyleChip::NumberValue))
            .map(|(_, rect)| *rect)
            .expect("NumberValue chip");
        let step_rect = strip
            .chips
            .iter()
            .find(|(chip, _)| matches!(chip, composer::StyleChip::NumberStep(1)))
            .map(|(_, rect)| *rect)
            .expect("NumberStep(+1) chip");

        let (vx, vy) = (
            value_rect.x + value_rect.width / 2,
            value_rect.y + value_rect.height / 2,
        );
        let (sx, sy) = (
            step_rect.x + step_rect.width / 2,
            step_rect.y + step_rect.height / 2,
        );

        // 悬停只读当前步数显示返回普通箭头而非手型指针，悬停步进按钮仍返回手型指针。
        assert_eq!(engine.cursor_for(vx, vy), CursorHint::Arrow);
        assert_eq!(engine.cursor_for(sx, sy), CursorHint::Pointer);

        // 点击只读步数区域不得破坏当前选区或改动序号起点。
        let before_start = engine.options.number_start;
        engine.handle_event(InputEvent::LeftDown { x: vx, y: vy });
        engine.handle_event(InputEvent::LeftUp { x: vx, y: vy });
        assert_eq!(engine.selection(), Some(initial_selection));
        assert_eq!(engine.options.number_start, before_start);
    }

    #[test]
    fn selection_history_recall_steps_through_up_to_12_clamped_rects() {
        let mut history = Vec::new();
        for i in 0..15u32 {
            history.push(PhysicalRect {
                x: i * 10,
                y: i * 5,
                width: 80 + i,
                height: 60 + i,
            });
        }
        // 截断至最多 12 条（保留最新索引 3..=14），且超出帧尺寸时安全钳制。
        let mut engine = SelectionEngine::new(200, 150, FeatureFlags::default())
            .with_selection_history(history);
        assert_eq!(engine.selection_history.len(), SELECTION_HISTORY_CAP);

        // 首次按 `,` 回溯最近一条（原索引 14: x=140, y=70, w=94, h=74 -> 钳制到 200x150 内）
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::HistoryPrev,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(engine.state(), &EngineState::Selected);
        let latest = engine.selection().expect("recalled latest");
        assert!(latest.x + latest.width <= 200 && latest.y + latest.height <= 150);
        assert_eq!((latest.width, latest.height), (94, 74));

        // 再按 `,` 回溯上一条（原索引 13: w=93, h=73）
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::HistoryPrev,
            shift: false,
        });
        let prev = engine.selection().expect("recalled prev");
        assert_eq!((prev.width, prev.height), (93, 73));

        // 按 `.` 前进回最新一条（w=94, h=74）
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::HistoryNext,
            shift: false,
        });
        assert_eq!(engine.selection(), Some(latest));
    }

    #[test]
    fn selection_pixel_ruler_measures_auto_and_manual_and_exits_on_escape() {
        let mut engine = SelectionEngine::new(400, 300, FeatureFlags::default());
        drag(&mut engine, (40, 40), (240, 180));
        let sel = engine.selection().expect("selection");

        // 按 U 进入像素标尺模式
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::ToggleRuler,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert!(engine.ruler_active());

        // 拖动拉出手动测距线，不破坏已有选区
        engine.handle_event(InputEvent::LeftDown { x: 50, y: 60 });
        engine.handle_event(InputEvent::PointerMove { x: 170, y: 60 });
        engine.handle_event(InputEvent::LeftUp { x: 170, y: 60 });
        assert_eq!(engine.ruler_line(), Some(((50, 60), (170, 60))));
        assert_eq!(engine.selection(), Some(sel));

        // 按 C 复制当前标尺读数
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyColor,
                shift: false,
            }),
            EngineOutcome::Action(SelectionAction::CopyColor)
        );

        // Esc 先退出标尺模式，保留选区不取消截图
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert!(!engine.ruler_active());
        assert_eq!(engine.selection(), Some(sel));
    }

    #[test]
    fn selected_state_independent_eyedropper_does_not_conflict_with_bubble_c_key() {
        let mut engine = inline_engine(400, 300);
        drag_selection(&mut engine, (40, 40), (240, 180));
        assert_eq!(engine.state(), &EngineState::Selected);
        assert!(!engine.magnifier_visible());

        // 选定态未开独立取色时，C 键选择气泡工具不冲突。
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::CopyColor,
            shift: false,
        });
        assert_eq!(engine.tool, Some(AnnotationTool::Bubble));

        // 按 D 唤出选定态独立取色放大镜
        engine.handle_event(InputEvent::PointerMove { x: 120, y: 100 });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::ToggleEyedropper,
            shift: false,
        });
        assert!(engine.eyedropper_active());
        assert!(engine.magnifier_visible());

        // 独立取色激活时，F 切格式、C 与左键均可复制色值
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::CycleColorFormat,
            shift: false,
        });
        assert_eq!(engine.color_format(), ColorFormat::Rgb);
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::CopyColor,
                shift: false,
            }),
            EngineOutcome::Action(SelectionAction::CopyColor)
        );
        assert_eq!(
            engine.handle_event(InputEvent::LeftDown { x: 120, y: 100 }),
            EngineOutcome::Action(SelectionAction::CopyColor)
        );

        // Esc 退出独立取色，仍保留选区
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Redraw
        );
        assert!(!engine.eyedropper_active());
        assert_eq!(engine.state(), &EngineState::Selected);
    }

    #[test]
    fn annotation_at_hits_centered_number_badge_top_left_quadrant_and_bubble_tail() {
        let mut engine = inline_engine(400, 300);
        drag_selection(&mut engine, (40, 40), (340, 260));
        // 依次在 (140, 120) 与 (260, 180) 放置两个居中序号徽章
        engine.select_tool(AnnotationTool::Number);
        engine.handle_event(InputEvent::LeftDown { x: 140, y: 120 });
        engine.handle_event(InputEvent::LeftUp { x: 140, y: 120 });
        engine.handle_event(InputEvent::LeftDown { x: 260, y: 180 });
        engine.handle_event(InputEvent::LeftUp { x: 260, y: 180 });
        assert_eq!(engine.annotations().len(), 2);

        // 光标悬停在第一个序号圆形徽章左上象限（圆心偏左上 6px）应直接命中索引 0，
        // 按 Delete 删除的是第 1 个（序号 1）而非末尾的序号 2。
        assert_eq!(engine.annotation_at(134, 114), Some(0));
        engine.handle_event(InputEvent::PointerMove { x: 134, y: 114 });
        engine.handle_event(InputEvent::Key {
            key: LogicalKey::Delete,
            shift: false,
        });
        assert_eq!(engine.annotations().len(), 1);
        assert!(matches!(
            engine.annotations()[0],
            Annotation::Number { value: 2, .. }
        ));

        // 放置带尾尖的气泡并验证包围盒包含尾尖
        let bubble = Annotation::Bubble {
            x: 100.0,
            y: 80.0,
            width: 80.0,
            height: 40.0,
            text: "hi".into(),
            size: 16.0,
            color: "#e11d48".into(),
            tail: Some((140.0, 150.0)),
        };
        let bounds = annotation_bounds(&bubble).expect("bubble bounds");
        assert!(
            bounds.3 >= 150.0,
            "bubble bounds should cover tail apex: {bounds:?}"
        );
    }

    #[test]
    fn shift_save_shortcut_and_toolbar_trigger_quick_save_in_region_and_window_modes() {
        let mut engine = inline_engine(800, 500);
        drag_selection(&mut engine, (40, 40), (360, 260));
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: true,
            }),
            EngineOutcome::Action(SelectionAction::QuickSave)
        );

        // 区域选区工具条必须直接暴露可见的 QuickSave 按钮并可点击触发。
        let quick_save_rect = engine
            .unified_toolbar()
            .and_then(|bar| {
                bar.buttons
                    .into_iter()
                    .find(|(action, _)| *action == SelectionAction::QuickSave)
                    .map(|(_, rect)| rect)
            })
            .expect("visible QuickSave button on region toolbar");
        let (qx, qy) = quick_save_rect.center();
        assert_eq!(
            engine.handle_event(InputEvent::LeftDown { x: qx, y: qy }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: qx, y: qy }),
            EngineOutcome::Action(SelectionAction::QuickSave)
        );

        // 窄屏溢出后的右键上下文菜单包含 QuickSave 入口并可点击触发。
        let mut narrow = SelectionEngine::new(
            180,
            240,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        );
        drag_selection(&mut narrow, (20, 20), (140, 140));
        assert_eq!(
            narrow.handle_event(InputEvent::RightDown { x: 60, y: 60 }),
            EngineOutcome::Redraw
        );
        let items = narrow.current_menu_items();
        assert!(
            items.contains(&SelectionAction::QuickSave),
            "narrow overflow context menu should include QuickSave: {items:?}"
        );
        let panel = composer::menu_panel(
            narrow.metrics(),
            narrow.menu_anchor(),
            narrow.size(),
            &items,
        );
        let separate = items.last() == Some(&SelectionAction::Cancel);
        let (_, menu_rect) = composer::scrolled_action_rects(
            narrow.metrics(),
            panel,
            &items,
            0,
            separate,
        )
        .into_iter()
        .find(|(action, _)| *action == SelectionAction::QuickSave)
        .expect("QuickSave rect in context menu");
        let (mx, my) = menu_rect.center();
        assert_eq!(
            narrow.handle_event(InputEvent::LeftDown { x: mx, y: my }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            narrow.handle_event(InputEvent::LeftUp { x: mx, y: my }),
            EngineOutcome::Action(SelectionAction::QuickSave)
        );

        let mut win_engine = SelectionEngine::new(400, 300, FeatureFlags::default())
            .with_workspace(WorkspaceRequest {
                mode: WorkspaceMode::Window,
                windows: vec![WorkspaceWindow {
                    id: "w1".into(),
                    app_name: "App".into(),
                    title: "Main".into(),
                    monitor_id: "m1".into(),
                    monitor_label: "Display 1".into(),
                    raw_width: 200,
                    raw_height: 120,
                    rect: Some(PhysicalRect {
                        x: 20,
                        y: 20,
                        width: 200,
                        height: 120,
                    }),
                }],
            });
        win_engine.handle_event(InputEvent::PointerMove { x: 80, y: 80 });
        assert_eq!(
            win_engine.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: true,
            }),
            EngineOutcome::WindowSelected(0)
        );
        assert_eq!(
            win_engine.take_window_action().unwrap().exit,
            WindowExit::QuickSave
        );
    }

    #[test]
    fn disabling_toolbar_quick_save_hides_button_and_blocks_shortcut_while_keeping_save() {
        let flags = FeatureFlags {
            toolbar_quick_save: false,
            ..FeatureFlags::default()
        };
        let mut engine = SelectionEngine::new(960, 600, flags);
        drag_selection(&mut engine, (120, 100), (420, 300));

        let toolbar = engine.unified_toolbar().expect("toolbar");
        assert!(
            !toolbar
                .buttons
                .iter()
                .any(|(action, _)| *action == SelectionAction::QuickSave),
            "toolbar should hide QuickSave when toolbar_quick_save is false"
        );
        assert!(
            !toolbar.menu.contains(&SelectionAction::QuickSave),
            "more menu should not include QuickSave when toolbar_quick_save is false"
        );
        assert!(
            !engine
                .current_menu_items()
                .contains(&SelectionAction::QuickSave),
            "context menu should not include QuickSave when toolbar_quick_save is false"
        );
        // Ctrl+Shift+S is disabled when quick save is turned off, while Ctrl+S still saves.
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: true,
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: false,
            }),
            EngineOutcome::Action(SelectionAction::Save)
        );

        // Shift+clicking Save degrades to Save when quick save is disabled.
        let save_rect = toolbar
            .buttons
            .iter()
            .find(|(action, _)| *action == SelectionAction::Save)
            .map(|(_, rect)| *rect)
            .expect("Save button should remain visible");
        let (sx, sy) = save_rect.center();
        engine.handle_event(InputEvent::ModifiersChanged {
            shift: true,
            ctrl: false,
            alt: false,
        });
        assert_eq!(
            engine.handle_event(InputEvent::LeftDown { x: sx, y: sy }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: sx, y: sy }),
            EngineOutcome::Action(SelectionAction::Save)
        );

        // Window mode also hides QuickSave and ignores Ctrl+Shift+S while keeping Ctrl+S.
        let mut win_engine = SelectionEngine::new(640, 420, flags).with_workspace(WorkspaceRequest {
            mode: WorkspaceMode::Window,
            windows: vec![WorkspaceWindow {
                id: "w1".into(),
                app_name: "App".into(),
                title: "Main".into(),
                monitor_id: "m1".into(),
                monitor_label: "Display 1".into(),
                raw_width: 240,
                raw_height: 160,
                rect: Some(PhysicalRect {
                    x: 40,
                    y: 40,
                    width: 240,
                    height: 160,
                }),
            }],
        });
        win_engine.handle_event(InputEvent::PointerMove { x: 100, y: 100 });
        assert_eq!(
            win_engine.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: true,
            }),
            EngineOutcome::Redraw
        );
        assert_eq!(
            win_engine.handle_event(InputEvent::Key {
                key: LogicalKey::SaveAction,
                shift: false,
            }),
            EngineOutcome::WindowSelected(0)
        );
        assert_eq!(
            win_engine.take_window_action().unwrap().exit,
            WindowExit::Save
        );
    }
}
