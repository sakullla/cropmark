use std::fs;

use serde::{Deserialize, Serialize};

use crate::annotate::{parse_hex_color, DEFAULT_COLOR};
use crate::beautify::BeautifyOptions;
use crate::hotkeys::Hotkeys;
use crate::i18n;

/// 序号工具起始值允许范围；超出时钳制。
pub const MIN_NUMBER_START: u32 = 1;
pub const MAX_NUMBER_START: u32 = 999;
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

/// 直接区域 OCR 完成后的默认动作偏好（R6）：
/// - `Preview`：打开预览窗口并自动展开 OCR 检视器（默认）；
/// - `SilentCopy`：静默识别并自动复制全文，右下角弹出带摘要与「查看检视器」入口的 Toast。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectOcrMode {
    #[default]
    Preview,
    SilentCopy,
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
    #[serde(default)]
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
            direct_ocr_mode: DirectOcrMode::Preview,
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

/// 截后角落快捷浮窗配置（R2）：默认关闭，不抢前台焦点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QuickAccessSettings {
    pub enabled: bool,
    pub corner: QuickAccessCorner,
    pub duration_secs: u32,
}

impl Default for QuickAccessSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            corner: QuickAccessCorner::BottomRight,
            duration_secs: DEFAULT_QUICK_ACCESS_SECONDS,
        }
    }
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
    #[serde(default)]
    pub capture: CaptureSettings,
    #[serde(default)]
    pub history: HistorySettings,
    #[serde(default)]
    pub export: ExportSettings,
    #[serde(default)]
    pub quick_access: QuickAccessSettings,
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

/// 选区与预览里出现哪些标注工具。工具实现都保留;关闭的只是不放进工具条。
/// 历史遗留的 `line`/`blur`/`pin` 字段已从结构体移除，serde 默认宽容忽略旧 JSON 里的这些键。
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
    /// 菜单里的取字。
    pub ocr: bool,
    /// 菜单里的识别二维码。
    pub qr: bool,
    /// 选区工具栏与菜单里的一键快速保存。
    #[serde(default = "default_true")]
    pub quick_save: bool,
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
            ocr: true,
            qr: true,
            quick_save: true,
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
        ocr: true,
        qr: false,
        quick_save: true,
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
        ocr: true,
        qr: true,
        quick_save: true,
    }
}

impl RegionTools {
    /// 绘制工具、取字、二维码仍是升级前的全部打开。直线/模糊/贴图不参与判断。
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
            && self.ocr
            && self.qr
            && self.quick_save
    }

    /// 修订 1 的未改动默认集合（忽略已废弃的 line/blur/pin 字段）。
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
            && self.ocr == v1.ocr
            && self.qr == v1.qr
            && self.quick_save == v1.quick_save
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
    fn unreadable_config_survives_migration_and_first_save() {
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
    }

    #[test]
    fn missing_file_loads_default_hotkeys_and_not_autostart() {
        let dir = std::env::temp_dir().join(format!("cropmark-settings-{}", std::process::id()));
        let path = dir.join("missing.json");
        let _ = fs::remove_file(&path);
        let loaded = load_from_path(&path);
        assert_eq!(loaded.hotkeys, Hotkeys::default());
    }

    #[test]
    fn roundtrip_hotkeys_without_storing_autostart_enabled() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-settings-save-{}", std::process::id()));
        let path = dir.join("settings.json");
        let stored = StoredSettings {
            hotkeys: Hotkeys {
                region: "Ctrl+Alt+R".into(),
                window: "Alt+Shift+W".into(),
                fullscreen: "Alt+Shift+S".into(),
                pin_clipboard: "Ctrl+Alt+P".into(),
                repeat_last_region: "PrintScreen".into(),
                direct_ocr: "Alt+Shift+O".into(),
                long_capture: "Alt+Shift+L".into(),
                recording: "Alt+Shift+R".into(),
                toggle_pins: "Alt+Shift+P".into(),
            },
            annotation_defaults: AnnotationDefaults {
                color: "#2563eb".into(),
                width: Some(5.0),
                text_size: Some(22.0),
                number_start: 5,
            },
            capture: CaptureSettings {
                delay_seconds: 5,
                capture_cursor: true,
                multi_monitor: false,
                long_capture: true,
                window_shadow: false,
                direct_ocr_mode: DirectOcrMode::SilentCopy,
            },
            history: HistorySettings {
                enabled: false,
                limit: 50,
                ocr_index_enabled: false,
            },
            export: ExportSettings {
                last_format: ExportFormat::Jpeg,
                save_dir: Some("D:/Cropmark".into()),
                last_dir: Some("C:/shots".into()),
                quality: ExportQuality::Low,
                beautify: BeautifyOptions {
                    preset: "ink".into(),
                    padding: 12,
                    radius: 6,
                    shadow: false,
                    ..Default::default()
                },
                filename_template: "shot_{mode}_{seq}".into(),
                apply_beautify: true,
                use_filename_template: true,
                auto_save: true,
                auto_copy: true,
            },
            quick_access: QuickAccessSettings {
                enabled: true,
                corner: QuickAccessCorner::TopRight,
                duration_secs: 12,
            },
            pin: PinSettings {
                restore: true,
                double_click_action: PinDoubleClickAction::ToggleThumbnail,
                pixel_mode: PinPixelMode::Nearest,
                text_theme: PinTextTheme::Dark,
                text_size: PinTextSize::Large,
            },
            update: UpdateSettings {
                check_on_startup: false,
            },
            recording: RecordingSettings {
                enabled: true,
                format: crate::record::RecordFormat::Mp4,
                fps: None,
                ..RecordingSettings::default()
            },
            region_tools: RegionTools::default(),
            last_region: Some(LastRegion {
                x: -640,
                y: 120,
                width: 320,
                height: 200,
            }),
            language: "en".into(),
            theme: "dark".into(),
            accent: "jade".into(),
            tray_left_click: TrayLeftClickAction::Region,
            onboarding_done: true,
            chrome_revision: CHROME_REVISION,
        };
        save_to_path(&path, &stored).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(!text.contains("autostart"));
        assert!(
            parsed["capture"].get("autoCopy").is_none(),
            "legacy capture.autoCopy must remain removed"
        );
        assert_eq!(parsed["export"]["autoCopy"], serde_json::json!(true));
        assert_eq!(parsed["export"]["autoSave"], serde_json::json!(true));
        assert_eq!(parsed["quickAccess"]["enabled"], serde_json::json!(true));
        assert!(!text.contains("finishAction"));
        // R9:旧功能开关与标注工具开关不再进入持久化结构。
        assert!(!text.contains("\"features\""));
        assert!(!text.contains("\"toggles\""));
        assert!(!text.contains("\"annotationTools\""));
        // 五项普通选项按各自结构以 camelCase 持久化。
        assert!(text.contains("\"captureCursor\""));
        assert!(text.contains("\"multiMonitor\""));
        assert!(text.contains("\"windowShadow\""));
        assert!(text.contains("\"applyBeautify\""));
        assert!(text.contains("\"useFilenameTemplate\""));
        assert!(text.contains("\"restore\""));
        let loaded = load_from_path(&path);
        assert_eq!(loaded.hotkeys.region, "Ctrl+Alt+R");
        assert_eq!(loaded.hotkeys.pin_clipboard, "Ctrl+Alt+P");
        assert_eq!(loaded.hotkeys.repeat_last_region, "PrintScreen");
        assert_eq!(loaded.hotkeys.direct_ocr, "Alt+Shift+O");
        assert_eq!(loaded.hotkeys.long_capture, "Alt+Shift+L");
        assert_eq!(loaded.hotkeys.recording, "Alt+Shift+R");
        assert_eq!(loaded.hotkeys.toggle_pins, "Alt+Shift+P");
        assert_eq!(loaded.tray_left_click, TrayLeftClickAction::Region);
        assert_eq!(loaded.annotation_defaults.color, "#2563eb");
        assert_eq!(loaded.annotation_defaults.width, Some(5.0));
        assert_eq!(loaded.annotation_defaults.text_size, Some(22.0));
        assert_eq!(loaded.annotation_defaults.number_start, 5);
        assert_eq!(loaded.capture.delay_seconds, 5);
        assert!(loaded.capture.capture_cursor);
        assert!(!loaded.capture.multi_monitor);
        assert!(!loaded.capture.window_shadow);
        assert!(!loaded.history.enabled);
        assert_eq!(loaded.history.limit, 50);
        assert_eq!(loaded.export.last_format, ExportFormat::Jpeg);
        assert_eq!(loaded.export.last_dir.as_deref(), Some("C:/shots"));
        assert_eq!(loaded.export.quality, ExportQuality::Low);
        assert_eq!(loaded.export.beautify.preset, "ink");
        assert_eq!(loaded.export.beautify.padding, 12);
        assert!(!loaded.export.beautify.shadow);
        assert_eq!(loaded.export.filename_template, "shot_{mode}_{seq}");
        assert!(loaded.export.apply_beautify);
        assert!(loaded.export.use_filename_template);
        assert!(loaded.pin.restore);
        assert!(!loaded.update.check_on_startup);
        assert!(text.contains("\"checkOnStartup\""));
        assert!(loaded.recording.enabled);
        assert_eq!(loaded.recording.format, crate::record::RecordFormat::Mp4);
        assert!(text.contains("\"recording\""));
        assert!(text.contains("\"format\": \"mp4\"") || text.contains("\"format\":\"mp4\""));
        assert_eq!(loaded.language, "en");
        assert_eq!(loaded.theme, "dark");
        assert_eq!(loaded.accent, "jade");
        assert!(loaded.onboarding_done);
        assert!(text.contains("\"onboardingDone\""));
        assert_eq!(
            loaded.last_region,
            Some(LastRegion {
                x: -640,
                y: 120,
                width: 320,
                height: 200
            })
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_hotkeys_without_clipboard_pin_keep_the_rest_intact() {
        let parsed: StoredSettings = serde_json::from_str(
            r#"{"hotkeys":{"region":"Ctrl+Alt+R","window":"Alt+Shift+W","fullscreen":"Alt+Shift+S"}}"#,
        )
        .unwrap();
        assert_eq!(parsed.hotkeys.region, "Ctrl+Alt+R");
        assert!(parsed.hotkeys.pin_clipboard.is_empty());
        assert_eq!(parsed.capture, CaptureSettings::default());
        assert_eq!(parsed.pin, PinSettings::default());
    }

    #[test]
    fn missing_annotation_defaults_field_loads_current_defaults() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-settings-style-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"hotkeys":{"region":"Ctrl+Alt+R","window":"Alt+Shift+W","fullscreen":"Alt+Shift+S"}}"#,
        )
        .unwrap();
        let loaded = load_from_path(&path);
        assert_eq!(loaded.annotation_defaults, AnnotationDefaults::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_annotation_defaults_are_sanitized() {
        let dirty = AnnotationDefaults {
            color: "rose".into(),
            width: Some(-3.0),
            text_size: Some(4.0),
            number_start: 0,
        };
        let clean = dirty.sanitized();
        assert_eq!(clean.color, crate::annotate::DEFAULT_COLOR);
        assert_eq!(clean.width, None);
        assert_eq!(clean.text_size, None);
        assert_eq!(clean.number_start, MIN_NUMBER_START);
    }

    #[test]
    fn annotation_defaults_default_number_start_and_clamp_range() {
        assert_eq!(AnnotationDefaults::default().number_start, 1);
        let low = AnnotationDefaults {
            number_start: 0,
            ..AnnotationDefaults::default()
        }
        .sanitized();
        assert_eq!(low.number_start, MIN_NUMBER_START);
        let high = AnnotationDefaults {
            number_start: 100_000,
            ..AnnotationDefaults::default()
        }
        .sanitized();
        assert_eq!(high.number_start, MAX_NUMBER_START);
        let exact = AnnotationDefaults {
            number_start: MAX_NUMBER_START,
            ..AnnotationDefaults::default()
        }
        .sanitized();
        assert_eq!(exact.number_start, MAX_NUMBER_START);
    }

    #[test]
    fn legacy_annotation_defaults_json_defaults_number_start() {
        let parsed: StoredSettings = serde_json::from_str(
            r##"{"annotationDefaults":{"color":"#2563eb","width":5.0,"textSize":22.0}}"##,
        )
        .unwrap();
        assert_eq!(parsed.annotation_defaults.number_start, 1);
        assert_eq!(parsed.annotation_defaults.color, "#2563eb");
        let serialized = serde_json::to_value(parsed.annotation_defaults).unwrap();
        assert_eq!(serialized["numberStart"], 1);
    }

    #[test]
    fn missing_option_fields_load_current_defaults() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-settings-options-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"hotkeys":{"region":"Ctrl+Alt+R","window":"Alt+Shift+W","fullscreen":"Alt+Shift+S"}}"#,
        )
        .unwrap();
        let loaded = load_from_path(&path);
        assert_eq!(loaded.capture, CaptureSettings::default());
        assert_eq!(loaded.export, ExportSettings::default());
        assert_eq!(loaded.pin, PinSettings::default());
        // 启动检查默认开启;旧配置缺字段时按默认读入。
        assert_eq!(loaded.update, UpdateSettings::default());
        assert!(UpdateSettings::default().check_on_startup);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_settings_roundtrip_in_camel_case() {
        let parsed: StoredSettings =
            serde_json::from_str(r#"{"update":{"checkOnStartup":false}}"#).unwrap();
        assert!(!parsed.update.check_on_startup);
        let serialized = serde_json::to_value(parsed.update).unwrap();
        assert_eq!(serialized["checkOnStartup"], false);
        assert!(!parsed.sanitized().update.check_on_startup);
    }

    #[test]
    fn ordinary_options_keep_defaults_and_new_install_enables_discoverable_features() {
        let capture = CaptureSettings::default();
        assert_eq!(capture.delay_seconds, 0);
        assert!(!capture.capture_cursor);
        assert!(capture.multi_monitor);
        assert!(capture.long_capture);
        let export = ExportSettings::default();
        assert!(!export.apply_beautify);
        assert!(!export.use_filename_template);
        assert!(!PinSettings::default().restore);
        // R8: 新安装默认开启长截图与录屏提升可发现性；格式默认 MP4，帧率未单独选过。
        assert!(RecordingSettings::default().enabled);
        assert_eq!(
            RecordingSettings::default().format,
            crate::record::RecordFormat::Mp4
        );
        assert_eq!(RecordingSettings::default().fps, None);
        assert_eq!(
            StoredSettings::default().tray_left_click,
            TrayLeftClickAction::Menu
        );
    }

    #[test]
    fn recording_and_long_capture_preserve_explicit_disabled_legacy_config() {
        let dir = std::env::temp_dir().join(format!(
            "cropmark-settings-preserve-off-{}",
            std::process::id()
        ));
        let path = dir.join("settings.json");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            &path,
            r#"{"capture":{"longCapture":false},"recording":{"enabled":false,"format":"mp4"},"chromeRevision":1}"#,
        )
        .unwrap();
        let loaded = load_from_path(&path);
        assert!(
            !loaded.capture.long_capture,
            "explicitly disabled longCapture must not be overwritten"
        );
        assert!(
            !loaded.recording.enabled,
            "explicitly disabled recording.enabled must not be overwritten"
        );
        assert_eq!(loaded.tray_left_click, TrayLeftClickAction::Menu);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_setting_roundtrips_and_new_install_defaults_enabled() {
        let missing: StoredSettings = serde_json::from_str("{}").unwrap();
        assert!(missing.recording.enabled);
        // 整段 recording 缺失时用新默认 MP4;启动迁移不会把它改回 GIF。
        assert_eq!(missing.recording.format, crate::record::RecordFormat::Mp4);
        // 旧文件只有 enabled(格式字段加入前):字段默认仍是 GIF,交给修订号迁移。
        let legacy: StoredSettings =
            serde_json::from_str(r#"{"recording":{"enabled":false}}"#).unwrap();
        assert!(!legacy.recording.enabled);
        assert_eq!(legacy.recording.format, crate::record::RecordFormat::Gif);
        let parsed: StoredSettings =
            serde_json::from_str(r#"{"recording":{"enabled":true,"format":"webp"}}"#).unwrap();
        assert!(parsed.recording.enabled);
        assert_eq!(parsed.recording.format, crate::record::RecordFormat::Webp);
        let serialized = serde_json::to_value(parsed.recording).unwrap();
        assert_eq!(serialized["enabled"], true);
        assert_eq!(serialized["format"], "webp");
        let rewritten = parsed.sanitized();
        assert!(rewritten.recording.enabled);
        assert_eq!(
            rewritten.recording.format,
            crate::record::RecordFormat::Webp
        );
        let text = serde_json::to_string(&rewritten).unwrap();
        assert!(
            text.contains(
                "\"recording\":{\"enabled\":true,\"format\":\"webp\",\"captureCursor\":true,\"highlightClicks\":false,\"showKeystrokes\":false}"
            ),
            "{text}"
        );
    }

    #[test]
    fn legacy_feature_settings_are_ignored_on_load() {
        let parsed: StoredSettings = serde_json::from_str(
            r#"{"features":{"ocrEntry":false,"pinEntry":false,"magnifier":false,"toolbarCopy":false,"toolbarSave":false,"toolbarPin":false,"cursorHints":false,"lastRegion":false,"ocrOrientation":false,"inlineAnnotation":false},"toggles":{"longCapture":false,"pinEnhance":false,"pinRestore":true,"exportBeautify":true,"captureCursor":true,"historyTools":false,"clipboardPin":false,"multiMonitor":false,"ocrPanel":false,"onboarding":false,"filenameTemplate":true},"annotationTools":{"rect":false,"spotlight":true}}"#,
        )
        .unwrap();
        // R9:旧开关键整组废弃、不迁移;五项普通选项回到精简后的默认值。
        assert!(!parsed.capture.capture_cursor);
        assert!(parsed.capture.multi_monitor);
        assert!(!parsed.export.apply_beautify);
        assert!(!parsed.export.use_filename_template);
        assert!(!parsed.pin.restore);
        // 旧键不再进入持久化结构;普通选项按各自结构写回。
        let serialized = serde_json::to_value(&parsed).unwrap();
        assert!(serialized.get("features").is_none());
        assert!(serialized.get("toggles").is_none());
        assert!(serialized.get("annotationTools").is_none());
        assert_eq!(serialized["capture"]["captureCursor"], false);
        assert_eq!(serialized["capture"]["multiMonitor"], true);
        assert_eq!(serialized["export"]["applyBeautify"], false);
        assert_eq!(serialized["export"]["useFilenameTemplate"], false);
        assert_eq!(serialized["pin"]["restore"], false);
    }

    #[test]
    fn legacy_keys_disappear_after_the_next_write_back() {
        let legacy: StoredSettings = serde_json::from_str(
            r#"{"toggles":{"pinRestore":true,"captureCursor":true,"multiMonitor":false,"exportBeautify":true,"filenameTemplate":true},"annotationTools":{"rect":false,"spotlight":true},"features":{"pinEntry":false},"regionTools":{"arrow":true,"line":true,"blur":true,"pin":true}}"#,
        )
        .unwrap();
        let rewritten = legacy.sanitized();
        let text = serde_json::to_string(&rewritten).unwrap();
        // 旧键与已废弃的 line/blur/pin 整组废弃:写回后文件里只剩新结构。
        assert!(!text.contains("\"toggles\""));
        assert!(!text.contains("\"annotationTools\""));
        assert!(!text.contains("\"features\""));
        assert!(!text.contains("\"line\""));
        assert!(!text.contains("\"blur\""));
        assert!(text.contains("\"pin\""));
        // 旧开关值不迁移,普通选项保持各自默认。
        assert!(!rewritten.pin.restore);
        assert!(!rewritten.capture.capture_cursor);
        assert!(rewritten.capture.multi_monitor);
        assert!(!rewritten.export.apply_beautify);
        assert!(!rewritten.export.use_filename_template);
    }

    #[test]
    fn capture_defaults_are_immediate() {
        let capture = CaptureSettings::default();
        assert_eq!(capture.delay_seconds, 0);
        assert_eq!(capture.delay_ms(), 0);
        assert!(capture.window_shadow);
    }

    #[test]
    fn legacy_capture_json_without_window_shadow_defaults_to_true() {
        let parsed: CaptureSettings =
            serde_json::from_str(r#"{"delaySeconds":3,"captureCursor":true,"multiMonitor":false}"#)
                .unwrap();
        assert_eq!(parsed.delay_seconds, 3);
        assert!(parsed.capture_cursor);
        assert!(!parsed.multi_monitor);
        assert!(parsed.window_shadow);

        let disabled: CaptureSettings =
            serde_json::from_str(r#"{"windowShadow":false}"#).unwrap();
        assert!(!disabled.window_shadow);
    }

    #[test]
    fn capture_sanitize_clamps_delay_and_keeps_valid_seconds() {
        let clamped = CaptureSettings {
            delay_seconds: 120,
            ..CaptureSettings::default()
        }
        .sanitized();
        assert_eq!(clamped.delay_seconds, MAX_DELAY_SECONDS);
        assert_eq!(clamped.delay_ms(), 60_000);

        let exact = CaptureSettings {
            delay_seconds: MAX_DELAY_SECONDS,
            ..CaptureSettings::default()
        }
        .sanitized();
        assert_eq!(exact.delay_seconds, 60);
    }

    #[test]
    fn missing_capture_field_loads_defaults() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-settings-capture-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"hotkeys":{"region":"Ctrl+Alt+R","window":"Alt+Shift+W","fullscreen":"Alt+Shift+S"}}"#,
        )
        .unwrap();
        let loaded = load_from_path(&path);
        assert_eq!(loaded.capture, CaptureSettings::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_settings_ignore_saved_finish_fields() {
        let parsed: StoredSettings = serde_json::from_str(
            r#"{"capture":{"delaySeconds":7,"autoCopy":false,"finishAction":"quiet"}}"#,
        )
        .unwrap();
        assert_eq!(parsed.capture.delay_seconds, 7);
        let serialized = serde_json::to_value(parsed.capture).unwrap();
        assert_eq!(serialized["delaySeconds"], 7);
        assert!(serialized.get("autoCopy").is_none());
        assert!(serialized.get("finishAction").is_none());
    }

    #[test]
    fn history_defaults_to_enabled_with_twenty_records() {
        let history = HistorySettings::default();
        assert!(history.enabled);
        assert_eq!(history.limit, 20);
        assert!(history.ocr_index_enabled);
        assert_eq!(history.sanitized(), history);
    }

    #[test]
    fn history_sanitize_clamps_limit_into_range() {
        let low = HistorySettings {
            enabled: false,
            limit: 1,
            ocr_index_enabled: false,
        }
        .sanitized();
        assert_eq!(low.limit, MIN_HISTORY_LIMIT);
        assert!(!low.enabled);
        assert!(!low.ocr_index_enabled);
        let high = HistorySettings {
            enabled: true,
            limit: 9_999,
            ocr_index_enabled: true,
        }
        .sanitized();
        assert_eq!(high.limit, MAX_HISTORY_LIMIT);
        let exact = HistorySettings {
            enabled: true,
            limit: MAX_HISTORY_LIMIT,
            ocr_index_enabled: true,
        }
        .sanitized();
        assert_eq!(exact.limit, MAX_HISTORY_LIMIT);
    }

    #[test]
    fn missing_history_field_loads_defaults() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-settings-history-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"hotkeys":{"region":"Ctrl+Alt+R","window":"Alt+Shift+W","fullscreen":"Alt+Shift+S"}}"#,
        )
        .unwrap();
        let loaded = load_from_path(&path);
        assert_eq!(loaded.history, HistorySettings::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_settings_deserialize_from_camel_case_json() {
        let parsed: StoredSettings =
            serde_json::from_str(r#"{"history":{"enabled":false,"limit":80}}"#).unwrap();
        assert!(!parsed.history.enabled);
        assert_eq!(parsed.history.limit, 80);
        let serialized = serde_json::to_value(parsed.history).unwrap();
        assert_eq!(serialized["enabled"], false);
        assert_eq!(serialized["limit"], 80);
    }

    #[test]
    fn export_defaults_to_png_lossless_without_directory() {
        let export = ExportSettings::default();
        assert_eq!(export.last_format, ExportFormat::Png);
        assert_eq!(export.last_dir, None);
        assert_eq!(export.quality, ExportQuality::High);
        assert_eq!(export.beautify, BeautifyOptions::default());
        assert!(export.filename_template.is_empty());
        assert_eq!(export.clone().sanitized(), export);
    }

    #[test]
    fn export_format_maps_known_extensions_case_insensitively() {
        assert_eq!(ExportFormat::from_extension("png"), Some(ExportFormat::Png));
        assert_eq!(
            ExportFormat::from_extension("JPG"),
            Some(ExportFormat::Jpeg)
        );
        assert_eq!(
            ExportFormat::from_extension("jpeg"),
            Some(ExportFormat::Jpeg)
        );
        assert_eq!(
            ExportFormat::from_extension("WebP"),
            Some(ExportFormat::Webp)
        );
        assert_eq!(ExportFormat::from_extension("bmp"), None);
        assert_eq!(ExportFormat::Png.extension(), "png");
        assert_eq!(ExportFormat::Jpeg.extension(), "jpg");
        assert_eq!(ExportFormat::Webp.extension(), "webp");
    }

    #[test]
    fn export_quality_tiers_map_to_distinct_encoder_values() {
        let high = ExportQuality::High.value();
        let medium = ExportQuality::Medium.value();
        let low = ExportQuality::Low.value();
        assert!(high > medium && medium > low);
        assert!(low >= 1 && high <= 100);
    }

    #[test]
    fn export_sanitize_drops_blank_directory() {
        let blank = ExportSettings {
            last_format: ExportFormat::Webp,
            save_dir: Some("  \t  ".into()),
            last_dir: Some("   ".into()),
            quality: ExportQuality::Medium,
            beautify: BeautifyOptions {
                preset: "missing".into(),
                padding: 9_999,
                radius: 9_999,
                shadow: true,
                ..Default::default()
            },
            filename_template: "  a\nb  ".into(),
            apply_beautify: true,
            use_filename_template: true,
            auto_save: false,
            auto_copy: false,
        }
        .sanitized();
        assert_eq!(blank.save_dir, None);
        assert_eq!(blank.last_dir, None);
        assert_eq!(blank.last_format, ExportFormat::Webp);
        assert_eq!(blank.quality, ExportQuality::Medium);
        assert_eq!(blank.beautify.preset, "paper");
        assert_eq!(blank.beautify.padding, 240);
        assert_eq!(blank.beautify.radius, 160);
        assert_eq!(blank.filename_template, "ab");
        // 普通选项不受清洗影响。
        assert!(blank.apply_beautify);
        assert!(blank.use_filename_template);
        assert!(blank.existing_directory().is_none());
    }

    #[test]
    fn missing_export_field_loads_defaults() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-settings-export-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"hotkeys":{"region":"Ctrl+Alt+R","window":"Alt+Shift+W","fullscreen":"Alt+Shift+S"}}"#,
        )
        .unwrap();
        let loaded = load_from_path(&path);
        assert_eq!(loaded.export, ExportSettings::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_settings_deserialize_from_camel_case_json() {
        let parsed: StoredSettings = serde_json::from_str(
            r#"{"export":{"lastFormat":"webp","lastDir":"D:/shots","quality":"low"}}"#,
        )
        .unwrap();
        assert_eq!(parsed.export.last_format, ExportFormat::Webp);
        assert_eq!(parsed.export.last_dir.as_deref(), Some("D:/shots"));
        assert_eq!(parsed.export.quality, ExportQuality::Low);
        assert_eq!(parsed.export.beautify, BeautifyOptions::default());
        assert!(parsed.export.filename_template.is_empty());
        let serialized = serde_json::to_value(parsed.export).unwrap();
        assert_eq!(serialized["lastFormat"], "webp");
        assert_eq!(serialized["lastDir"], "D:/shots");
        assert_eq!(serialized["quality"], "low");
    }

    #[test]
    fn export_existing_directory_is_only_used_when_present() {
        let dir = std::env::temp_dir().join(format!(
            "cropmark-settings-export-dir-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let present = ExportSettings {
            last_format: ExportFormat::Png,
            last_dir: Some(dir.to_string_lossy().into_owned()),
            quality: ExportQuality::High,
            ..ExportSettings::default()
        };
        assert_eq!(present.existing_directory(), Some(dir.as_path()));
        let missing = ExportSettings {
            last_format: ExportFormat::Png,
            last_dir: Some(dir.join("gone").to_string_lossy().into_owned()),
            quality: ExportQuality::High,
            ..ExportSettings::default()
        };
        assert!(missing.existing_directory().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_save_dir_takes_precedence_over_last_dir_and_sanitizes() {
        let root = std::env::temp_dir().join(format!("cropmark-save-dir-{}", std::process::id()));
        let fixed = root.join("fixed");
        let last = root.join("last");
        fs::create_dir_all(&fixed).unwrap();
        fs::create_dir_all(&last).unwrap();

        let export = ExportSettings {
            save_dir: Some(format!("  {}  ", fixed.display())),
            last_dir: Some(last.to_string_lossy().into_owned()),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(export.configured_save_dir(), Some(fixed.to_string_lossy().as_ref()));
        assert_eq!(export.existing_directory(), Some(fixed.as_path()));

        let legacy_json = r#"{"regionTools":{"arrow":true,"ocr":true,"qr":false}}"#;
        let parsed: StoredSettings = serde_json::from_str(legacy_json).unwrap();
        assert!(parsed.region_tools.quick_save);

        let off_json = r#"{"regionTools":{"quickSave":false}}"#;
        let parsed_off: StoredSettings = serde_json::from_str(off_json).unwrap();
        assert!(!parsed_off.region_tools.quick_save);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_last_region_field_loads_none() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-settings-region-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"hotkeys":{"region":"Ctrl+Alt+R","window":"Alt+Shift+W","fullscreen":"Alt+Shift+S"}}"#,
        )
        .unwrap();
        let loaded = load_from_path(&path);
        assert_eq!(loaded.last_region, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn last_region_deserializes_from_camel_case_and_survives_roundtrip() {
        let parsed: StoredSettings =
            serde_json::from_str(r#"{"lastRegion":{"x":-1920,"y":40,"width":640,"height":480}}"#)
                .unwrap();
        assert_eq!(
            parsed.last_region,
            Some(LastRegion {
                x: -1920,
                y: 40,
                width: 640,
                height: 480
            })
        );
        let serialized = serde_json::to_value(parsed.last_region).unwrap();
        assert_eq!(serialized["x"], -1920);
        assert_eq!(serialized["width"], 640);
    }

    #[test]
    fn zero_sized_last_region_is_rejected() {
        let zero = LastRegion {
            x: 0,
            y: 0,
            width: 0,
            height: 400,
        };
        assert_eq!(zero.sanitized(), None);
        assert_eq!(
            zero.clamp_to_monitors(&[LastRegion {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080
            }]),
            None
        );
    }

    #[test]
    fn last_region_inside_monitor_keeps_size_and_picks_that_monitor() {
        let region = LastRegion {
            x: 100,
            y: 200,
            width: 300,
            height: 150,
        };
        let monitors = [
            LastRegion {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
            LastRegion {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            },
        ];
        assert_eq!(region.clamp_to_monitors(&monitors), Some((1, region)));
    }

    #[test]
    fn last_region_clamped_into_best_overlapping_monitor() {
        // 区域跨屏(左屏 500px + 右屏 300px):选重叠更大的左屏并裁剪。
        let region = LastRegion {
            x: -500,
            y: 100,
            width: 800,
            height: 400,
        };
        let monitors = [
            LastRegion {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
            LastRegion {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            },
        ];
        assert_eq!(
            region.clamp_to_monitors(&monitors),
            Some((
                0,
                LastRegion {
                    x: -500,
                    y: 100,
                    width: 500,
                    height: 400
                }
            ))
        );
    }

    #[test]
    fn last_region_is_cropped_when_resolution_shrinks() {
        // 上次区域超出右/下边缘:只保留仍可见的重叠部分,不越界。
        let region = LastRegion {
            x: 2000,
            y: 1300,
            width: 800,
            height: 600,
        };
        let monitors = [LastRegion {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        }];
        assert_eq!(
            region.clamp_to_monitors(&monitors),
            Some((
                0,
                LastRegion {
                    x: 2000,
                    y: 1300,
                    width: 560,
                    height: 140
                }
            ))
        );
    }

    #[test]
    fn last_region_without_intersection_or_monitors_is_rejected() {
        let region = LastRegion {
            x: 5000,
            y: 5000,
            width: 200,
            height: 200,
        };
        let monitors = [LastRegion {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }];
        assert_eq!(region.clamp_to_monitors(&monitors), None);
        assert_eq!(region.clamp_to_monitors(&[]), None);
        // 显示器缩放到另一位置后原区域同样失效,不得越界。
        let moved = LastRegion {
            x: 4000,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(region.clamp_to_monitors(&[moved]), None);
    }

    #[test]
    fn last_region_negative_origin_is_preserved_when_monitor_unchanged() {
        let region = LastRegion {
            x: -1910,
            y: 20,
            width: 300,
            height: 200,
        };
        let monitors = [LastRegion {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        }];
        assert_eq!(region.clamp_to_monitors(&monitors), Some((0, region)));
    }

    #[test]
    fn language_defaults_to_system_and_rejects_unknown_values() {
        assert_eq!(default_language_setting(), "system");
        assert_eq!(sanitize_language("zh-CN"), "zh-CN");
        assert_eq!(sanitize_language(" en "), "en");
        assert_eq!(sanitize_language("system"), "system");
        assert_eq!(sanitize_language("fr-FR"), "system");
        assert_eq!(sanitize_language(""), "system");
    }

    #[test]
    fn missing_language_field_loads_system_default() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-settings-lang-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"hotkeys":{"region":"Ctrl+Alt+R","window":"Alt+Shift+W","fullscreen":"Alt+Shift+S"}}"#,
        )
        .unwrap();
        let loaded = load_from_path(&path);
        assert_eq!(loaded.language, i18n::SYSTEM_LANGUAGE);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn language_deserializes_from_camel_case_json() {
        let parsed: StoredSettings = serde_json::from_str(r#"{"language":"en"}"#).unwrap();
        assert_eq!(parsed.language, "en");
        let serialized = serde_json::to_value(StoredSettings {
            language: "zh-CN".into(),
            ..StoredSettings::default()
        })
        .unwrap();
        assert_eq!(serialized["language"], "zh-CN");
    }

    #[test]
    fn theme_and_accent_default_and_sanitize() {
        let parsed: StoredSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed.theme, DEFAULT_THEME);
        assert_eq!(parsed.accent, DEFAULT_ACCENT);
        assert_eq!(sanitize_theme("dark"), "dark");
        assert_eq!(sanitize_theme("neon"), DEFAULT_THEME);
        assert_eq!(sanitize_accent("jade"), "jade");
        assert_eq!(sanitize_accent("magenta"), DEFAULT_ACCENT);
    }

    #[test]
    fn onboarding_auto_opens_once_until_the_window_is_closed() {
        let defaults = StoredSettings::default();
        assert!(!defaults.onboarding_done);
        // R9:引导开关移除,常开;只看是否已关闭过。
        assert!(should_auto_open_onboarding(false));
        assert!(!should_auto_open_onboarding(true));

        let fresh: StoredSettings = serde_json::from_str("{}").unwrap();
        assert!(!fresh.onboarding_done);
        assert!(should_auto_open_onboarding(fresh.onboarding_done));

        // 旧配置没有该字段:视为尚未看过引导,而不是把整份设置判坏。
        let legacy: StoredSettings = serde_json::from_str(
            r#"{"hotkeys":{"region":"Alt+Shift+A","window":"Alt+Shift+W","fullscreen":"Alt+Shift+S"}}"#,
        )
        .unwrap();
        assert!(!legacy.onboarding_done);
        assert_eq!(legacy.hotkeys.region, "Alt+Shift+A");

        let done: StoredSettings =
            serde_json::from_str(r#"{"onboardingDone":true,"toggles":{"onboarding":true}}"#)
                .unwrap();
        assert!(done.onboarding_done);
        assert!(!should_auto_open_onboarding(done.onboarding_done));

        // 旧 toggles.onboarding=false 被忽略:不能关掉常开的首次引导。
        let old_off: StoredSettings =
            serde_json::from_str(r#"{"toggles":{"onboarding":false}}"#).unwrap();
        assert!(!old_off.onboarding_done);
        assert!(should_auto_open_onboarding(old_off.onboarding_done));
    }

    fn legacy_all_region_tools() -> RegionTools {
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
            ocr: true,
            qr: true,
            quick_save: true,
        }
    }

    #[test]
    fn new_region_tools_default_to_common_tools_and_ocr() {
        let tools = RegionTools::default();
        assert!(
            tools.arrow
                && tools.rect
                && tools.ellipse
                && tools.highlighter
                && tools.mosaic
                && tools.text
                && tools.number
                && tools.spotlight
                && tools.magnifier
                && tools.bubble
                && tools.erase
                && tools.ocr
                && tools.qr
        );
        assert!(!tools.sticker);
    }

    #[test]
    fn v1_default_upgrades_to_v2_while_explicit_user_preferences_stay_intact() {
        let mut untouched = StoredSettings {
            chrome_revision: 1,
            region_tools: v1_default_region_tools(),
            ..StoredSettings::default()
        };
        assert!(migrate_chrome_defaults(&mut untouched));
        assert_eq!(untouched.region_tools, RegionTools::default());
        assert_eq!(untouched.chrome_revision, CHROME_REVISION);

        // 用户在 v1 中显式关闭了 arrow（或打开了某项自定义组合），升级 v2 时不得覆写。
        let mut custom = StoredSettings {
            chrome_revision: 1,
            region_tools: RegionTools {
                arrow: false,
                ..v1_default_region_tools()
            },
            ..StoredSettings::default()
        };
        assert!(migrate_chrome_defaults(&mut custom));
        assert!(!custom.region_tools.arrow);
        assert!(!custom.region_tools.number);
        assert!(!custom.region_tools.qr);
        assert_eq!(custom.chrome_revision, CHROME_REVISION);
    }

    #[test]
    fn missing_revision_migrates_all_on_tools_and_gif_once() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-settings-chrome-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir_all(&dir).unwrap();
        let legacy = serde_json::json!({
            "regionTools": legacy_all_region_tools(),
            "recording": { "enabled": false, "format": "gif" }
        });
        fs::write(&path, serde_json::to_string(&legacy).unwrap()).unwrap();
        let loaded = load_from_path(&path);
        assert_eq!(loaded.region_tools, RegionTools::default());
        assert_eq!(loaded.recording.format, crate::record::RecordFormat::Mp4);
        assert_eq!(loaded.chrome_revision, CHROME_REVISION);
        // 再次读取不再改写:用户之后全开或改回 GIF 都保持。
        let mut again = loaded.clone();
        again.region_tools = legacy_all_region_tools();
        again.recording.format = crate::record::RecordFormat::Gif;
        assert!(!migrate_chrome_defaults(&mut again));
        assert_eq!(again.region_tools, legacy_all_region_tools());
        assert_eq!(again.recording.format, crate::record::RecordFormat::Gif);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_revision_keeps_a_custom_tool_mix_but_still_moves_gif() {
        let mut stored: StoredSettings = serde_json::from_str(
            r#"{"regionTools":{"arrow":true,"rect":false,"ellipse":true,"highlighter":true,"mosaic":true,"text":true,"number":true,"spotlight":true,"magnifier":true,"bubble":true,"sticker":true,"erase":true,"ocr":true,"qr":true},"recording":{"enabled":true,"format":"gif"}}"#,
        )
        .unwrap();
        assert!(migrate_chrome_defaults(&mut stored));
        assert!(!stored.region_tools.rect);
        assert!(stored.region_tools.number);
        assert_eq!(stored.recording.format, crate::record::RecordFormat::Mp4);
        assert_eq!(stored.chrome_revision, CHROME_REVISION);
    }

    #[test]
    fn missing_revision_keeps_webp_and_mp4() {
        let mut webp: StoredSettings =
            serde_json::from_str(r#"{"recording":{"enabled":false,"format":"webp"}}"#).unwrap();
        assert!(migrate_chrome_defaults(&mut webp));
        assert_eq!(webp.recording.format, crate::record::RecordFormat::Webp);
        let mut mp4: StoredSettings =
            serde_json::from_str(r#"{"recording":{"enabled":false,"format":"mp4"}}"#).unwrap();
        // 缺 regionTools 时按旧的全开读入,所以工具会迁到新默认,格式保持 MP4。
        assert!(migrate_chrome_defaults(&mut mp4));
        assert_eq!(mp4.recording.format, crate::record::RecordFormat::Mp4);
        assert_eq!(mp4.region_tools, RegionTools::default());
    }

    #[test]
    fn recording_fps_only_keeps_the_three_steps() {
        assert_eq!(
            RecordingSettings {
                enabled: true,
                format: crate::record::RecordFormat::Mp4,
                fps: Some(60),
                ..RecordingSettings::default()
            }
            .sanitized()
            .fps,
            None
        );
        assert_eq!(
            RecordingSettings {
                enabled: false,
                format: crate::record::RecordFormat::Gif,
                fps: Some(15),
                ..RecordingSettings::default()
            }
            .sanitized()
            .fps,
            Some(15)
        );
    }

    #[test]
    fn legacy_recording_json_defaults_cursor_on_and_input_overlays_off() {
        let parsed: RecordingSettings =
            serde_json::from_str(r#"{"enabled":true,"format":"mp4"}"#).unwrap();
        assert!(parsed.capture_cursor);
        assert!(!parsed.highlight_clicks);
        assert!(!parsed.show_keystrokes);
    }

    #[test]
    fn quick_access_and_auto_export_default_off_and_sanitize_bounds() {
        let legacy: StoredSettings = serde_json::from_str(r#"{"export":{"lastFormat":"webp"}}"#)
            .expect("legacy json parses cleanly");
        assert!(!legacy.export.auto_save);
        assert!(!legacy.export.auto_copy);
        assert!(!legacy.quick_access.enabled);
        assert_eq!(legacy.quick_access.corner, QuickAccessCorner::BottomRight);
        assert_eq!(
            legacy.quick_access.duration_secs,
            DEFAULT_QUICK_ACCESS_SECONDS
        );

        let clamped_low = QuickAccessSettings {
            enabled: true,
            corner: QuickAccessCorner::TopLeft,
            duration_secs: 0,
        }
        .sanitized();
        assert_eq!(clamped_low.duration_secs, MIN_QUICK_ACCESS_SECONDS);

        let clamped_high = QuickAccessSettings {
            enabled: true,
            corner: QuickAccessCorner::TopRight,
            duration_secs: 999,
        }
        .sanitized();
        assert_eq!(clamped_high.duration_secs, MAX_QUICK_ACCESS_SECONDS);
    }

    #[test]
    fn export_and_import_settings_roundtrip_and_reject_corrupted_or_future_versions() {
        let mut settings = StoredSettings::default();
        settings.annotation_defaults.number_start = 42;
        settings.capture.direct_ocr_mode = DirectOcrMode::SilentCopy;
        settings.history.ocr_index_enabled = false;
        settings.history.limit = 88;
        settings.theme = "dark".into();
        settings.chrome_revision = CHROME_REVISION;

        let json = export_settings_json(&settings).expect("export json");
        let imported = import_settings_json(&json).expect("import json");
        assert_eq!(imported.annotation_defaults.number_start, 42);
        assert_eq!(imported.capture.direct_ocr_mode, DirectOcrMode::SilentCopy);
        assert!(!imported.history.ocr_index_enabled);
        assert_eq!(imported.history.limit, 88);
        assert_eq!(imported.theme, "dark");

        // Malformed JSON
        assert!(import_settings_json("{not valid").is_err());
        // Wrong format identifier
        assert!(
            import_settings_json(r#"{"format":"other-app","version":1,"settings":{}}"#).is_err()
        );
        // Future unsupported version
        let future = format!(
            r#"{{"format":"{}","version":{},"settings":{{}}}}"#,
            CONFIG_EXPORT_FORMAT,
            CONFIG_EXPORT_VERSION + 1
        );
        assert!(import_settings_json(&future).is_err());
        // Version 0 invalid
        let zero = format!(
            r#"{{"format":"{}","version":0,"settings":{{}}}}"#,
            CONFIG_EXPORT_FORMAT
        );
        assert!(import_settings_json(&zero).is_err());
        // Missing settings object
        let missing = format!(
            r#"{{"format":"{}","version":1}}"#,
            CONFIG_EXPORT_FORMAT
        );
        assert!(import_settings_json(&missing).is_err());
    }
}
