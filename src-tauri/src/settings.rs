use std::fs;

use serde::{Deserialize, Serialize};

use crate::annotate::{parse_hex_color, DEFAULT_COLOR};
use crate::beautify::BeautifyOptions;
use crate::hotkeys::Hotkeys;
use crate::i18n;

/// 序号工具起始值允许范围；超出时钳制。
pub use cropmark_core::{MAX_NUMBER_START, MIN_NUMBER_START};
/// 选区工具与录屏格式的一次性迁移修订号。写过之后不再猜测旧默认。
pub const CHROME_REVISION: u32 = 2;
/// 导出配置文件包格式版本号。导入高于此版本的文件将被安全拒绝，防止误覆盖当前设置。
pub const CONFIG_EXPORT_VERSION: u32 = 1;
/// 导出配置文件格式标识。
pub const CONFIG_EXPORT_FORMAT: &str = "cropmark-settings";
/// 录屏帧率只允许这三档。`None` 表示还没单独选过。
pub const RECORDING_FPS_CHOICES: [u32; 3] = [10, 15, 30];

fn default_true() -> bool {
    true
}

/// 标注样式默认值：color 为 #hex；width/text_size 为 None 时沿用现有自动推导；
/// number_start 为序号工具第一次放置的编号，连续放置自动递增并跨会话保留。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AnnotationDefaults {
    pub color: String,
    pub width: Option<f64>,
    pub text_size: Option<f64>,
    pub number_start: u32,
}

impl Default for AnnotationDefaults {
    fn default() -> Self {
        Self {
            color: DEFAULT_COLOR.into(),
            width: None,
            text_size: None,
            number_start: MIN_NUMBER_START,
        }
    }
}

impl AnnotationDefaults {
    /// 非法颜色回退默认色，非正/非有限数值回退 None（自动推导），
    /// 起始序号钳制到 1–999。
    pub fn sanitized(self) -> Self {
        let color = if parse_hex_color(&self.color).is_some() {
            self.color
        } else {
            DEFAULT_COLOR.into()
        };
        let width = self
            .width
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|value| value.min(20.0));
        let text_size = self
            .text_size
            .filter(|value| value.is_finite() && *value >= 8.0)
            .map(|value| value.min(96.0));
        Self {
            color,
            width,
            text_size,
            number_start: self.number_start.clamp(MIN_NUMBER_START, MAX_NUMBER_START),
        }
    }
}

/// 延时合法上限(秒)。
pub const MAX_DELAY_SECONDS: u32 = 60;

/// 直接区域 OCR 完成后的默认动作偏好（R5）：
/// - `SilentCopy`：新配置默认——静默识别并自动复制全文，弹出带摘要与「打开预览」入口的 Toast；
/// - `Preview`：打开预览窗口并自动展开 OCR 检视器（加载旧版未含该字段的配置时保留此原值）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectOcrMode {
    Preview,
    #[default]
    SilentCopy,
}

fn legacy_direct_ocr_mode() -> DirectOcrMode {
    DirectOcrMode::Preview
}

fn legacy_capture_settings() -> CaptureSettings {
    CaptureSettings {
        direct_ocr_mode: DirectOcrMode::Preview,
        ..CaptureSettings::default()
    }
}

/// 截取延时与采集普通选项(R9)。完成后去向由浮层工作区决定,不再保存
/// 「完成后动作」或「自动复制」。旧配置里的 `autoCopy` / `finishAction` 会被
/// serde 忽略,也不会再写回。`capture_cursor` / `multi_monitor` 是配置精简后
/// 保留的五项普通选项之二,默认值与精简前的同名开关一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureSettings {
    pub delay_seconds: u32,
    /// 抓屏时是否把鼠标指针画进截图。默认关闭。
    pub capture_cursor: bool,
    /// 全屏截取是否提供「全部显示器 / 指定显示器」子菜单。默认开启;
    /// 关闭时全屏只抓指针所在屏。
    pub multi_monitor: bool,
    /// 长截图入口。默认关闭;关闭时托盘和选区都不出现长截图。
    pub long_capture: bool,
    /// 窗口截图是否保留柔和外投影（macOS 原生投影 / Windows & Linux 透明画布投影）。默认开启。
    pub window_shadow: bool,
    /// 直接区域 OCR 完成后的行为偏好（打开预览检视器 / 静默识别并自动复制）。
    #[serde(default = "legacy_direct_ocr_mode")]
    pub direct_ocr_mode: DirectOcrMode,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            delay_seconds: 0,
            capture_cursor: false,
            multi_monitor: true,
            long_capture: true,
            window_shadow: true,
            direct_ocr_mode: DirectOcrMode::SilentCopy,
        }
    }
}

impl CaptureSettings {
    /// 延时钳制到 0–60;布尔选项无非法值。
    pub fn sanitized(self) -> Self {
        Self {
            delay_seconds: self.delay_seconds.min(MAX_DELAY_SECONDS),
            ..self
        }
    }

    pub fn delay_ms(&self) -> u64 {
        u64::from(self.delay_seconds) * 1000
    }
}

/// 历史记录上限允许范围(条):低于 5 会被钳制,高于 200 会被钳制。
pub const MIN_HISTORY_LIMIT: u32 = 5;
pub const MAX_HISTORY_LIMIT: u32 = 200;

/// 本地截图历史(R2/R6):关闭后不新增记录,已有关闭前记录保留;
/// limit 为保留条数上限,超出时按时间淘汰最旧的非收藏条目;
/// `ocr_index_enabled` 控制是否在空闲低优先级后台为历史截图建立纯离线文字索引以支持全文搜图。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HistorySettings {
    pub enabled: bool,
    pub limit: u32,
    #[serde(default = "default_true")]
    pub ocr_index_enabled: bool,
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            limit: 20,
            ocr_index_enabled: true,
        }
    }
}

impl HistorySettings {
    /// limit 钳制到 5–200;布尔无非法值。
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            limit: self.limit.clamp(MIN_HISTORY_LIMIT, MAX_HISTORY_LIMIT),
            ocr_index_enabled: self.ocr_index_enabled,
        }
    }
}

/// 导出格式(R3):保存对话框中以用户输入的扩展名推导;缺失或未知时
/// 回退 `last_format`。PNG 为默认格式且保持无损。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
}

impl ExportFormat {
    /// 规范扩展名:无/未知扩展名时补全,不保留 jpeg 等别名。
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    /// `jpg`/`jpeg` 一律视为 JPEG;大小写不敏感;未知扩展名返回 None。
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Webp => "WebP",
        }
    }
}

/// 导出质量档位(R3):三档,仅 JPEG/WebP 生效,PNG 忽略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportQuality {
    #[default]
    High,
    Medium,
    Low,
}

impl ExportQuality {
    /// 编码器质量值(1–100):高/中/低三档须可观察到文件大小差异。
    pub fn value(self) -> u8 {
        match self {
            Self::High => 90,
            Self::Medium => 75,
            Self::Low => 55,
        }
    }
}

/// 导出记忆(R3/R11/R9):上次格式、固定保存位置、上次保存目录、质量档位,以及美化参数、
/// 是否套用美化与文件名模板、是否套用模板。后两项是配置精简后保留的普通选项,
/// 默认值与精简前的同名开关一致(都默认关闭)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExportSettings {
    pub last_format: ExportFormat,
    /// 用户显式设置的保存位置：优先用于快速保存、截后自动保存以及保存对话框默认目录，
    /// 不会被单次「另存为」操作覆盖。
    #[serde(default)]
    pub save_dir: Option<String>,
    pub last_dir: Option<String>,
    pub quality: ExportQuality,
    #[serde(default)]
    pub beautify: BeautifyOptions,
    #[serde(default)]
    pub filename_template: String,
    /// 复制/保存/静默复制是否套用美化。默认关闭。
    pub apply_beautify: bool,
    /// 预览保存是否套用文件名模板。默认关闭。
    pub use_filename_template: bool,
    /// 截后自动保存（按默认导出目录与模板静默落盘，默认关闭）。
    #[serde(default)]
    pub auto_save: bool,
    /// 截后自动复制（完成截图时自动写入剪贴板，默认关闭）。
    #[serde(default)]
    pub auto_copy: bool,
    /// 高分屏按 1× 逻辑分辨率导出（开启且 frame.scale > 1.0 时按 Lanczos3 高质量降采样，默认关闭，R10）。
    #[serde(default)]
    pub export_1x: bool,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            last_format: ExportFormat::Png,
            save_dir: None,
            last_dir: None,
            quality: ExportQuality::High,
            beautify: BeautifyOptions::default(),
            filename_template: String::new(),
            apply_beautify: false,
            use_filename_template: false,
            auto_save: false,
            auto_copy: false,
            export_1x: false,
        }
    }
}

impl ExportSettings {
    /// 空白目录按未记录处理;格式/档位由枚举解析保证合法。
    /// 美化参数与模板按各自上限清洗,不改上次格式与目录与布尔选项。
    pub fn sanitized(self) -> Self {
        Self {
            last_format: self.last_format,
            save_dir: self
                .save_dir
                .map(|dir| dir.trim().to_string())
                .filter(|dir| !dir.is_empty()),
            last_dir: self.last_dir.filter(|dir| !dir.trim().is_empty()),
            quality: self.quality,
            beautify: self.beautify.sanitized(),
            filename_template: crate::filename_template::sanitize_template(&self.filename_template),
            ..self
        }
    }

    /// 用户显式配置的保存位置（去首尾空白且非空）。
    pub fn configured_save_dir(&self) -> Option<&str> {
        self.save_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
    }

    /// 当前生效的自定义或记忆保存目录：优先显式配置的 `save_dir`，其次 `last_dir`。
    pub fn effective_configured_dir(&self) -> Option<&str> {
        self.configured_save_dir().or_else(|| {
            self.last_dir
                .as_deref()
                .map(str::trim)
                .filter(|dir| !dir.is_empty())
        })
    }

    /// 对话框起始目录:优先显式保存位置,其次上次目录;目录已不存在时忽略,避免弹窗定位失败。
    pub fn existing_directory(&self) -> Option<&std::path::Path> {
        if let Some(dir) = self.configured_save_dir() {
            let path = std::path::Path::new(dir);
            if path.is_dir() {
                return Some(path);
            }
        }
        let dir = self.last_dir.as_deref()?;
        let path = std::path::Path::new(dir);
        path.is_dir().then_some(path)
    }
}

/// 角落快捷浮窗停留时长合法范围（秒）。
pub const MIN_QUICK_ACCESS_SECONDS: u32 = 3;
pub const MAX_QUICK_ACCESS_SECONDS: u32 = 30;
pub const DEFAULT_QUICK_ACCESS_SECONDS: u32 = 8;

/// 截后角落快捷浮窗停靠角落（R2）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickAccessCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

impl QuickAccessCorner {
    pub const ALL: [Self; 4] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];
}

fn legacy_quick_access_enabled() -> bool {
    false
}

fn legacy_quick_access_settings() -> QuickAccessSettings {
    QuickAccessSettings {
        enabled: false,
        ..QuickAccessSettings::default()
    }
}

/// 截后角落快捷浮窗配置（R1）：新配置默认开启，不抢前台焦点；
/// 加载旧版未含该字段或显式 `enabled: false` 的配置文件时严格保留原状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QuickAccessSettings {
    #[serde(default = "legacy_quick_access_enabled")]
    pub enabled: bool,
    pub corner: QuickAccessCorner,
    pub duration_secs: u32,
}

impl Default for QuickAccessSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            corner: QuickAccessCorner::BottomRight,
            duration_secs: DEFAULT_QUICK_ACCESS_SECONDS,
        }
    }
}

/// 预览画布滚轮行为偏好（R2）：默认平移（Cmd/Ctrl+滚轮缩放），可切换为滚轮直接缩放。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewWheelMode {
    #[default]
    Pan,
    Zoom,
}

/// 预览与画布偏好（R2）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PreviewSettings {
    pub wheel_mode: PreviewWheelMode,
}

/// 离线 OCR 引擎设置（R5）：默认 Auto 优先启用平台本地离线加速，失败自动回退 CPU ONNX。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OcrSettings {
    pub backend: crate::ocr::OcrBackendPreference,
}

impl QuickAccessSettings {
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            corner: self.corner,
            duration_secs: self
                .duration_secs
                .clamp(MIN_QUICK_ACCESS_SECONDS, MAX_QUICK_ACCESS_SECONDS),
        }
    }

    pub fn duration(self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(
            self.duration_secs
                .clamp(MIN_QUICK_ACCESS_SECONDS, MAX_QUICK_ACCESS_SECONDS),
        ))
    }
}

/// 贴图双击默认行为（R5）：默认关闭（向后兼容），可选折叠缩略图/复制/标注。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinDoubleClickAction {
    #[default]
    Close,
    ToggleThumbnail,
    Copy,
    Annotate,
}

/// 贴图缩放像素渲染策略（R5）：默认 >=200% 自动切换最近邻清晰像素，也可强制平滑或像素模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinPixelMode {
    #[default]
    Auto,
    Smooth,
    Nearest,
}

/// 文本贴图卡片主题（R5）：浅色 / 深色。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PinTextTheme {
    #[default]
    Light,
    Dark,
}

/// 文本贴图默认字号档位（R5）：紧凑 / 标准 / 大号。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PinTextSize {
    Compact,
    #[default]
    Normal,
    Large,
}

/// 贴图设置(R5/R9):重启恢复、双击自定义行为、像素缩放策略与文本卡片主题/字号。
/// 所有新增字段均带 `#[serde(default)]`，覆盖升级旧配置保持 100% 向后兼容。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PinSettings {
    pub restore: bool,
    pub double_click_action: PinDoubleClickAction,
    pub pixel_mode: PinPixelMode,
    pub text_theme: PinTextTheme,
    pub text_size: PinTextSize,
}

/// 更新检查普通选项:启动时是否静默比对 GitHub 最新发布。默认开启;
/// 关闭后仍可从托盘与设置页手动检查。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateSettings {
    pub check_on_startup: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            check_on_startup: true,
        }
    }
}

/// 录屏开关:默认开启。关闭时托盘与选区不出现录屏入口。
/// 新安装格式默认 MP4。`fps` 只接受 10/15/30;没选过时为 None,
/// 由录制侧按格式取默认档。旧文件缺格式字段时仍按 GIF 读入,再由修订号迁移。
/// R7:默认开启录制鼠标指针(`capture_cursor = true`),点击波纹高亮与按键提示胶囊默认关闭。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecordingSettings {
    pub enabled: bool,
    #[serde(default = "legacy_recording_format")]
    pub format: crate::record::RecordFormat,
    /// 用户选定的帧率。缺省或非法值按「未选过」处理,不另开第四档。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    /// 录屏是否录制真实鼠标指针（默认开启）。
    #[serde(default = "default_true")]
    pub capture_cursor: bool,
    /// 录屏是否显示鼠标点击波纹高亮（默认关闭）。
    #[serde(default)]
    pub highlight_clicks: bool,
    /// 录屏是否显示按键提示胶囊（默认关闭，录制中可一键切换以保护密码隐私）。
    #[serde(default)]
    pub show_keystrokes: bool,
}

fn legacy_recording_format() -> crate::record::RecordFormat {
    crate::record::RecordFormat::Gif
}

impl Default for RecordingSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            format: crate::record::RecordFormat::Mp4,
            fps: None,
            capture_cursor: true,
            highlight_clicks: false,
            show_keystrokes: false,
        }
    }
}

impl RecordingSettings {
    /// 帧率只保留 10/15/30;其它数值丢掉,避免设置里出现第四档。
    pub fn sanitized(self) -> Self {
        let fps = self.fps.filter(|fps| RECORDING_FPS_CHOICES.contains(fps));
        Self { fps, ..self }
    }
}

/// 上次区域(R6):成功完成区域截图后记住的全局物理像素矩形(多显示器桌面允许负坐标),
/// 托盘的"上次区域"用它直取,不再进入交互选区。分辨率/缩放/显示器变化后使用时
/// 按当前显示器并集钳制,保证裁剪始终落在实际抓取的显示器帧内。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl LastRegion {
    /// 宽高为 0 的记录不是有效区域(其余字段天然合法)。
    pub fn sanitized(self) -> Option<Self> {
        (self.width > 0 && self.height > 0).then_some(self)
    }

    pub fn right(&self) -> i64 {
        i64::from(self.x) + i64::from(self.width)
    }

    pub fn bottom(&self) -> i64 {
        i64::from(self.y) + i64::from(self.height)
    }

    /// 与另一矩形求交;无交集(或任一矩形为空)返回 None。
    pub fn intersection(&self, other: &LastRegion) -> Option<LastRegion> {
        let left = i64::from(self.x).max(i64::from(other.x));
        let top = i64::from(self.y).max(i64::from(other.y));
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= left || bottom <= top {
            return None;
        }
        Some(LastRegion {
            x: left as i32,
            y: top as i32,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        })
    }

    /// 按当前显示器矩形列表钳制:选重叠面积最大的显示器,把区域裁剪进该显示器。
    /// 返回 `(显示器索引, 钳制后的区域)`;与所有显示器都无交集时返回 None,
    /// 调用方应提示并回到"暂无记录"而不是硬裁/越界。
    /// 显示器分辨率变大时保持原尺寸(不放大),变小或移位时只裁剪重叠部分。
    pub fn clamp_to_monitors(&self, monitors: &[LastRegion]) -> Option<(usize, LastRegion)> {
        let region = self.sanitized()?;
        let mut best: Option<(usize, u64)> = None;
        for (index, monitor) in monitors.iter().enumerate() {
            let Some(overlap) = region.intersection(monitor) else {
                continue;
            };
            let area = u64::from(overlap.width) * u64::from(overlap.height);
            let better = match best {
                Some((_, best_area)) => area > best_area,
                None => true,
            };
            if better {
                best = Some((index, area));
            }
        }
        let (index, _) = best?;
        let overlap = region.intersection(&monitors[index])?;
        Some((index, overlap))
    }
}

/// 托盘图标左键点击行为偏好（R8）：默认打开托盘菜单，可选立即区域截图或打开主中心。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrayLeftClickAction {
    #[default]
    Menu,
    Region,
    Hub,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSettings {
    #[serde(default)]
    pub hotkeys: Hotkeys,
    #[serde(default)]
    pub annotation_defaults: AnnotationDefaults,
    #[serde(default = "legacy_capture_settings")]
    pub capture: CaptureSettings,
    #[serde(default)]
    pub history: HistorySettings,
    #[serde(default)]
    pub export: ExportSettings,
    #[serde(default = "legacy_quick_access_settings")]
    pub quick_access: QuickAccessSettings,
    #[serde(default)]
    pub preview: PreviewSettings,
    #[serde(default)]
    pub ocr: OcrSettings,
    #[serde(default)]
    pub pin: PinSettings,
    #[serde(default)]
    pub update: UpdateSettings,
    #[serde(default)]
    pub recording: RecordingSettings,
    /// 选区工具开关。缺字段时按升级前的「全部打开」读入,由修订号决定是否改成新默认。
    #[serde(default = "legacy_region_tools")]
    pub region_tools: RegionTools,
    #[serde(default)]
    pub last_region: Option<LastRegion>,
    /// 界面语言(R12):`system | zh-CN | en`;未知值按 system 处理。
    #[serde(default = "default_language_setting")]
    pub language: String,
    /// 界面主题：`system | light | dark`；未知值按 system 处理。
    #[serde(default = "default_theme_setting")]
    pub theme: String,
    /// 主题强调色：`cobalt | iris | amber | jade | graphite`；未知值按 cobalt。
    #[serde(default = "default_accent_setting")]
    pub accent: String,
    /// 托盘图标左键点击行为偏好（R8）。
    #[serde(default)]
    pub tray_left_click: TrayLeftClickAction,
    /// 首次引导窗口已关闭。默认 false;关闭引导后写 true,之后不再自动打开。
    /// 旧配置缺少该字段时按未完成处理(R9:引导开关移除,只看该标记)。
    #[serde(default)]
    pub onboarding_done: bool,
    /// 选区工具与录屏格式的一次性修订号。0 表示还没迁移过。
    #[serde(default)]
    pub chrome_revision: u32,
}

impl StoredSettings {
    /// 原生宿主读盘后的统一清洗：非法语言/主题/上限回退默认或钳制，
    /// 与 legacy `SessionState::from_stored` 的运行时权威值一致。
    pub fn sanitized(self) -> Self {
        Self {
            annotation_defaults: self.annotation_defaults.sanitized(),
            capture: self.capture.sanitized(),
            history: self.history.sanitized(),
            export: self.export.sanitized(),
            quick_access: self.quick_access.sanitized(),
            recording: self.recording.sanitized(),
            last_region: self.last_region.and_then(LastRegion::sanitized),
            language: sanitize_language(&self.language),
            theme: sanitize_theme(&self.theme),
            accent: sanitize_accent(&self.accent),
            ..self
        }
    }
}

pub fn default_language_setting() -> String {
    i18n::SYSTEM_LANGUAGE.to_string()
}

pub const DEFAULT_THEME: &str = "system";
pub const DEFAULT_ACCENT: &str = "cobalt";

pub fn default_theme_setting() -> String {
    DEFAULT_THEME.to_string()
}

pub fn default_accent_setting() -> String {
    DEFAULT_ACCENT.to_string()
}

/// 主题值合法化：只接受 system/light/dark，其余回退默认。
pub fn sanitize_theme(value: &str) -> String {
    match value.trim() {
        "system" | "light" | "dark" => value.trim().to_string(),
        _ => DEFAULT_THEME.to_string(),
    }
}

/// 强调色合法化：只接受五种预设，其余回退默认。
pub fn sanitize_accent(value: &str) -> String {
    match value.trim() {
        "cobalt" | "iris" | "amber" | "jade" | "graphite" => value.trim().to_string(),
        _ => DEFAULT_ACCENT.to_string(),
    }
}

/// 语言设置值的合法化:只接受三种取值,其余(含空值)回退 system。
pub fn sanitize_language(value: &str) -> String {
    match value.trim() {
        "zh-CN" => "zh-CN".to_string(),
        "en" => "en".to_string(),
        _ => i18n::SYSTEM_LANGUAGE.to_string(),
    }
}

/// 导出/导入配置文件包结构（R8）：携带明确格式标识与版本号，导入时严格校验拒绝损坏或高版本文件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedSettingsEnvelope {
    pub format: String,
    pub version: u32,
    pub settings: StoredSettings,
}

/// 将当前设置序列化为带版本与格式头的 JSON 字符串，便于跨设备迁移或备份。
pub fn export_settings_json(settings: &StoredSettings) -> Result<String, String> {
    let envelope = ExportedSettingsEnvelope {
        format: CONFIG_EXPORT_FORMAT.to_string(),
        version: CONFIG_EXPORT_VERSION,
        settings: settings.clone().sanitized(),
    };
    serde_json::to_string_pretty(&envelope).map_err(|e| e.to_string())
}

/// 校验并反序列化导出的配置文件 JSON；损坏、格式不符或版本高于当前支持上限时
/// 安全拒绝且返回本地化错误文案，绝不覆盖当前有效配置。
pub fn import_settings_json(raw: &str) -> Result<StoredSettings, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|_| i18n::t("settings.config.import_invalid"))?;
    let Some(obj) = value.as_object() else {
        return Err(i18n::t("settings.config.import_invalid"));
    };
    let format = obj
        .get("format")
        .and_then(|v| v.as_str())
        .ok_or_else(|| i18n::t("settings.config.import_invalid"))?;
    if format != CONFIG_EXPORT_FORMAT {
        return Err(i18n::t("settings.config.import_invalid"));
    }
    let version = obj
        .get("version")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| i18n::t("settings.config.import_invalid"))?;
    if version == 0 || version > u64::from(CONFIG_EXPORT_VERSION) {
        return Err(i18n::tp(
            "settings.config.import_unsupported_version",
            &[
                ("version", &version.to_string()),
                ("supported", &CONFIG_EXPORT_VERSION.to_string()),
            ],
        ));
    }
    let settings_val = obj
        .get("settings")
        .filter(|v| v.is_object())
        .ok_or_else(|| i18n::t("settings.config.import_invalid"))?;
    let mut parsed: StoredSettings = serde_json::from_value(settings_val.clone())
        .map_err(|_| i18n::t("settings.config.import_invalid"))?;
    migrate_chrome_defaults(&mut parsed);
    Ok(parsed.sanitized())
}

/// 选区与预览里出现哪些非基础标注工具与动作。工具实现都保留;关闭的只是不放进工具条。
/// 历史遗留的 `line`/`blur` 字段已从结构体移除，serde 默认宽容忽略旧 JSON 里的这些键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RegionTools {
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
    /// 选区工具栏与菜单里的贴图入口。
    #[serde(default = "default_true")]
    pub pin: bool,
    /// 菜单里的取字。
    pub ocr: bool,
    /// 菜单里的识别二维码。
    pub qr: bool,
    /// 选区工具栏与菜单里的一键快速保存。
    #[serde(default = "default_true")]
    pub quick_save: bool,
    /// 选区与预览里的像素标尺。
    #[serde(default = "default_true")]
    pub ruler: bool,
    /// 选区与预览里的取色器。
    #[serde(default = "default_true")]
    pub eyedropper: bool,
    /// 选区菜单里的色值格式切换（HEX / RGB / HSL）。
    #[serde(default = "default_true")]
    pub color_format: bool,
    /// 选区菜单里的历史选区回溯（上一个 / 下一个选区）。
    #[serde(default = "default_true")]
    pub selection_history: bool,
}

impl Default for RegionTools {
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
            sticker: false,
            erase: true,
            pin: true,
            ocr: true,
            qr: true,
            quick_save: true,
            ruler: true,
            eyedropper: true,
            color_format: true,
            selection_history: true,
        }
    }
}

/// 修订 1 时的默认工具集合（用于区分未自定义过的旧默认与用户显式关闭）。
fn v1_default_region_tools() -> RegionTools {
    RegionTools {
        arrow: true,
        rect: true,
        ellipse: true,
        highlighter: true,
        mosaic: true,
        text: true,
        number: false,
        spotlight: false,
        magnifier: false,
        bubble: false,
        sticker: false,
        erase: false,
        pin: true,
        ocr: true,
        qr: false,
        quick_save: true,
        ruler: true,
        eyedropper: true,
        color_format: true,
        selection_history: true,
    }
}

/// 升级前没有 `regionTools` 字段时,运行时等于全部打开。
fn legacy_region_tools() -> RegionTools {
    RegionTools {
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
        pin: true,
        ocr: true,
        qr: true,
        quick_save: true,
        ruler: true,
        eyedropper: true,
        color_format: true,
        selection_history: true,
    }
}

impl RegionTools {
    /// 绘制工具、取字、二维码仍是升级前的全部打开。直线/模糊不参与判断。
    fn is_legacy_all_enabled(self) -> bool {
        self.arrow
            && self.rect
            && self.ellipse
            && self.highlighter
            && self.mosaic
            && self.text
            && self.number
            && self.spotlight
            && self.magnifier
            && self.bubble
            && self.sticker
            && self.erase
            && self.pin
            && self.ocr
            && self.qr
            && self.quick_save
            && self.ruler
            && self.eyedropper
            && self.color_format
            && self.selection_history
    }

    /// 修订 1 的未改动默认集合（忽略已废弃的 line/blur 字段）。
    fn is_v1_default(self) -> bool {
        let v1 = v1_default_region_tools();
        self.arrow == v1.arrow
            && self.rect == v1.rect
            && self.ellipse == v1.ellipse
            && self.highlighter == v1.highlighter
            && self.mosaic == v1.mosaic
            && self.text == v1.text
            && self.number == v1.number
            && self.spotlight == v1.spotlight
            && self.magnifier == v1.magnifier
            && self.bubble == v1.bubble
            && self.sticker == v1.sticker
            && self.erase == v1.erase
            && self.pin == v1.pin
            && self.ocr == v1.ocr
            && self.qr == v1.qr
            && self.quick_save == v1.quick_save
            && self.ruler == v1.ruler
            && self.eyedropper == v1.eyedropper
            && self.color_format == v1.color_format
            && self.selection_history == v1.selection_history
    }
}

/// 修订号迁移：
/// - `chrome_revision == 0`：旧版全开工具迁到新默认，GIF 迁到 MP4（用户自定义组合保持原样）；
/// - `chrome_revision == 1`：仅当工具仍为未改动过的 v1 默认时升级到新默认（开启高频标注与二维码），
///   绝不覆写用户已显式自定义的工具开关。
///
/// 返回 true 表示本次写入了新修订号。
pub fn migrate_chrome_defaults(stored: &mut StoredSettings) -> bool {
    if stored.chrome_revision >= CHROME_REVISION {
        return false;
    }
    if stored.chrome_revision == 0 {
        if stored.region_tools.is_legacy_all_enabled() {
            stored.region_tools = RegionTools::default();
        }
        if stored.recording.format == crate::record::RecordFormat::Gif {
            stored.recording.format = crate::record::RecordFormat::Mp4;
        }
    } else if stored.region_tools.is_v1_default() {
        stored.region_tools = RegionTools::default();
    }
    stored.chrome_revision = CHROME_REVISION;
    true
}

pub fn load_from_path(path: &std::path::Path) -> StoredSettings {
    match fs::read_to_string(path) {
        Ok(text) => {
            let Ok(mut stored) = serde_json::from_str::<StoredSettings>(&text) else {
                // Never apply a migration to fallback values and overwrite the original.
                log::warn!("could not parse settings, using defaults for this session");
                return StoredSettings::default();
            };
            stored.recording = stored.recording.sanitized();
            if migrate_chrome_defaults(&mut stored) {
                let _ = save_to_path(path, &stored);
            }
            stored
        }
        Err(_) => {
            let mut stored = StoredSettings {
                language: default_language_setting(),
                theme: default_theme_setting(),
                accent: default_accent_setting(),
                ..StoredSettings::default()
            };
            migrate_chrome_defaults(&mut stored);
            stored
        }
    }
}

pub fn save_to_path(path: &std::path::Path, settings: &StoredSettings) -> Result<(), String> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    // Keep an unreadable legacy config recoverable even if onboarding saves immediately.
    match fs::read(path) {
        Ok(bytes) if serde_json::from_slice::<StoredSettings>(&bytes).is_err() => {
            let mut backup = tempfile::Builder::new()
                .prefix("settings-recovery-")
                .suffix(".json")
                .tempfile_in(parent)
                .map_err(|e| e.to_string())?;
            backup.write_all(&bytes).map_err(|e| e.to_string())?;
            backup.keep().map_err(|e| e.to_string())?;
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

/// 全新配置且尚未看过引导时自动打开一次。关闭窗口后 `done` 为 true。
pub fn should_auto_open_onboarding(done: bool) -> bool {
    !done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn settings_roundtrip_migration_clamping_and_last_region() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");

        assert_eq!(load_from_path(&path).hotkeys, Hotkeys::default());
        let stored = StoredSettings {
            hotkeys: Hotkeys {
                region: "Ctrl+Alt+R".into(),
                pin_clipboard: "Ctrl+Alt+P".into(),
                recording: "Alt+Shift+R".into(),
                ..Hotkeys::default()
            },
            annotation_defaults: AnnotationDefaults {
                color: "#2563eb".into(),
                width: Some(5.0),
                text_size: Some(22.0),
                number_start: 5,
            },
            capture: CaptureSettings {
                delay_seconds: 5,
                window_shadow: false,
                direct_ocr_mode: DirectOcrMode::SilentCopy,
                ..CaptureSettings::default()
            },
            history: HistorySettings {
                enabled: false,
                limit: 50,
                ocr_index_enabled: false,
            },
            export: ExportSettings {
                last_format: ExportFormat::Jpeg,
                save_dir: Some("D:/Cropmark".into()),
                quality: ExportQuality::Low,
                apply_beautify: true,
                use_filename_template: true,
                auto_save: true,
                auto_copy: true,
                ..ExportSettings::default()
            },
            quick_access: QuickAccessSettings {
                enabled: true,
                corner: QuickAccessCorner::TopRight,
                duration_secs: 12,
            },
            last_region: Some(LastRegion { x: -640, y: 120, width: 320, height: 200 }),
            language: "en".into(),
            theme: "dark".into(),
            accent: "jade".into(),
            onboarding_done: true,
            chrome_revision: CHROME_REVISION,
            ..StoredSettings::default()
        };
        save_to_path(&path, &stored).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("autostart") && !raw.contains("\"features\"") && !raw.contains("\"toggles\""));
        let loaded = load_from_path(&path);
        assert_eq!(loaded.hotkeys.region, "Ctrl+Alt+R");
        assert_eq!(loaded.export.last_format, ExportFormat::Jpeg);
        assert_eq!(loaded.last_region, stored.last_region);

        assert_eq!(sanitize_language("fr-FR"), "system");
        assert_eq!(sanitize_theme("neon"), DEFAULT_THEME);
        assert_eq!(sanitize_accent("magenta"), DEFAULT_ACCENT);
        assert_eq!(
            QuickAccessSettings { enabled: true, corner: QuickAccessCorner::TopLeft, duration_secs: 999 }.sanitized().duration_secs,
            MAX_QUICK_ACCESS_SECONDS
        );
        assert_eq!(
            RecordingSettings { enabled: true, format: crate::record::RecordFormat::Mp4, fps: Some(60), ..RecordingSettings::default() }.sanitized().fps,
            None
        );

        let mut v1 = StoredSettings {
            chrome_revision: 1,
            region_tools: v1_default_region_tools(),
            ..StoredSettings::default()
        };
        assert!(migrate_chrome_defaults(&mut v1));
        assert_eq!(v1.region_tools, RegionTools::default());
        assert_eq!(v1.chrome_revision, CHROME_REVISION);

        let mut custom: StoredSettings = serde_json::from_str(
            r#"{"regionTools":{"arrow":true,"rect":false,"ellipse":true,"highlighter":true,"mosaic":true,"text":true,"number":true,"spotlight":true,"magnifier":true,"bubble":true,"sticker":true,"erase":true,"ocr":true,"qr":true},"recording":{"enabled":true,"format":"gif"}}"#,
        )
        .unwrap();
        assert!(migrate_chrome_defaults(&mut custom));
        assert!(!custom.region_tools.rect);
        assert_eq!(custom.recording.format, crate::record::RecordFormat::Mp4);

        let monitors = [
            LastRegion { x: -1920, y: 0, width: 1920, height: 1080 },
            LastRegion { x: 0, y: 0, width: 2560, height: 1440 },
        ];
        assert_eq!(
            LastRegion { x: -500, y: 100, width: 800, height: 400 }.clamp_to_monitors(&monitors),
            Some((0, LastRegion { x: -500, y: 100, width: 500, height: 400 }))
        );
        assert_eq!(LastRegion { x: 0, y: 0, width: 0, height: 400 }.clamp_to_monitors(&monitors), None);
        assert_eq!(LastRegion { x: 5000, y: 5000, width: 200, height: 200 }.clamp_to_monitors(&monitors), None);
    }

    #[test]
    fn settings_import_export_and_corrupted_file_backup_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let original = b"{invalid";
        fs::write(&path, original).unwrap();
        let loaded = load_from_path(&path);
        assert_eq!(fs::read(&path).unwrap(), original);
        save_to_path(&path, &loaded).unwrap();
        save_to_path(&path, &loaded).unwrap();
        let backups: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|p| p != &path)
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).unwrap(), original);

        let mut settings = StoredSettings::default();
        settings.annotation_defaults.number_start = 42;
        settings.capture.direct_ocr_mode = DirectOcrMode::SilentCopy;
        settings.history.limit = 88;
        settings.theme = "dark".into();
        let json = export_settings_json(&settings).expect("export json");
        let imported = import_settings_json(&json).expect("import json");
        assert_eq!(imported.annotation_defaults.number_start, 42);
        assert_eq!(imported.history.limit, 88);
        assert_eq!(imported.theme, "dark");

        assert!(import_settings_json("{not valid").is_err());
        assert!(import_settings_json(r#"{"format":"other-app","version":1,"settings":{}}"#).is_err());
        let future = format!(
            r#"{{"format":"{}","version":{},"settings":{{}}}}"#,
            CONFIG_EXPORT_FORMAT,
            CONFIG_EXPORT_VERSION + 1
        );
        assert!(import_settings_json(&future).is_err());
    }

    #[test]
    fn new_defaults_and_legacy_json_preservation() {
        let dir = tempfile::tempdir().unwrap();
        let fresh_path = dir.path().join("fresh.json");

        // Fresh install defaults (R1, R2, R5, R10)
        let fresh = load_from_path(&fresh_path);
        assert!(fresh.quick_access.enabled);
        assert_eq!(fresh.capture.direct_ocr_mode, DirectOcrMode::SilentCopy);
        assert_eq!(fresh.preview.wheel_mode, PreviewWheelMode::Pan);
        assert_eq!(fresh.ocr.backend, crate::ocr::OcrBackendPreference::Auto);
        assert!(!fresh.export.export_1x);
        assert!(fresh.region_tools.pin);
        assert!(fresh.region_tools.ruler);
        assert!(fresh.region_tools.eyedropper);
        assert!(fresh.region_tools.color_format);
        assert!(fresh.region_tools.selection_history);

        // Save and reload preserves new defaults
        save_to_path(&fresh_path, &fresh).unwrap();
        let reloaded = load_from_path(&fresh_path);
        assert!(reloaded.quick_access.enabled);
        assert_eq!(reloaded.capture.direct_ocr_mode, DirectOcrMode::SilentCopy);
        assert_eq!(reloaded.preview.wheel_mode, PreviewWheelMode::Pan);
        assert_eq!(reloaded.ocr.backend, crate::ocr::OcrBackendPreference::Auto);
        assert!(!reloaded.export.export_1x);
        assert!(reloaded.region_tools.pin);
        assert!(reloaded.region_tools.ruler);
        assert!(reloaded.region_tools.eyedropper);
        assert!(reloaded.region_tools.color_format);
        assert!(reloaded.region_tools.selection_history);

        // Legacy JSON with explicit old values keeps them untouched
        let legacy_explicit_path = dir.path().join("legacy_explicit.json");
        fs::write(
            &legacy_explicit_path,
            r#"{
                "quickAccess": { "enabled": false, "corner": "top_left", "durationSecs": 6 },
                "capture": { "delaySeconds": 2, "directOcrMode": "preview" },
                "regionTools": { "arrow": true, "rect": false, "ocr": true, "qr": true },
                "chromeRevision": 2
            }"#,
        )
        .unwrap();
        let loaded_explicit = load_from_path(&legacy_explicit_path);
        assert!(!loaded_explicit.quick_access.enabled);
        assert_eq!(loaded_explicit.quick_access.corner, QuickAccessCorner::TopLeft);
        assert_eq!(loaded_explicit.capture.direct_ocr_mode, DirectOcrMode::Preview);
        assert_eq!(loaded_explicit.preview.wheel_mode, PreviewWheelMode::Pan);
        assert_eq!(loaded_explicit.ocr.backend, crate::ocr::OcrBackendPreference::Auto);
        assert!(!loaded_explicit.export.export_1x);
        assert!(!loaded_explicit.region_tools.rect);
        assert!(loaded_explicit.region_tools.pin);
        assert!(loaded_explicit.region_tools.ruler);
        assert!(loaded_explicit.region_tools.eyedropper);
        assert!(loaded_explicit.region_tools.color_format);
        assert!(loaded_explicit.region_tools.selection_history);

        // Older JSON omitting quickAccess / directOcrMode keeps pre-upgrade behavior
        let legacy_minimal_path = dir.path().join("legacy_minimal.json");
        fs::write(
            &legacy_minimal_path,
            r#"{
                "hotkeys": { "region": "Alt+Shift+A", "window": "Alt+Shift+W", "fullscreen": "Alt+Shift+S" },
                "capture": { "delaySeconds": 1 },
                "chromeRevision": 2
            }"#,
        )
        .unwrap();
        let loaded_minimal = load_from_path(&legacy_minimal_path);
        assert!(!loaded_minimal.quick_access.enabled);
        assert_eq!(loaded_minimal.capture.direct_ocr_mode, DirectOcrMode::Preview);

        // Custom values roundtrip cleanly
        let custom_path = dir.path().join("custom.json");
        let mut custom = StoredSettings::default();
        custom.preview.wheel_mode = PreviewWheelMode::Zoom;
        custom.ocr.backend = crate::ocr::OcrBackendPreference::CpuOnnx;
        custom.export.export_1x = true;
        custom.region_tools.pin = false;
        custom.region_tools.ruler = false;
        custom.region_tools.eyedropper = false;
        custom.region_tools.color_format = false;
        custom.region_tools.selection_history = false;
        save_to_path(&custom_path, &custom).unwrap();
        let loaded_custom = load_from_path(&custom_path);
        assert_eq!(loaded_custom.preview.wheel_mode, PreviewWheelMode::Zoom);
        assert_eq!(loaded_custom.ocr.backend, crate::ocr::OcrBackendPreference::CpuOnnx);
        assert!(loaded_custom.export.export_1x);
        assert!(!loaded_custom.region_tools.pin);
        assert!(!loaded_custom.region_tools.ruler);
        assert!(!loaded_custom.region_tools.eyedropper);
        assert!(!loaded_custom.region_tools.color_format);
        assert!(!loaded_custom.region_tools.selection_history);
    }
}
