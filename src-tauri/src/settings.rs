use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::annotate::{parse_hex_color, DEFAULT_COLOR};
use crate::autostart::{self, AutostartRejection, AutostartState};
use crate::beautify::BeautifyOptions;
use crate::hotkeys::{self, CaptureMode, HotkeyErrors, Hotkeys};
use crate::i18n::{self, Language};

/// 序号工具起始值允许范围；超出时钳制。
pub const MIN_NUMBER_START: u32 = 1;
pub const MAX_NUMBER_START: u32 = 999;
/// 选区工具与录屏格式的一次性迁移修订号。写过之后不再猜测旧默认。
pub const CHROME_REVISION: u32 = 1;
/// 录屏帧率只允许这三档。`None` 表示还没单独选过。
pub const RECORDING_FPS_CHOICES: [u32; 3] = [10, 15, 30];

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
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            delay_seconds: 0,
            capture_cursor: false,
            multi_monitor: true,
            long_capture: false,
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

/// 本地截图历史(R2):关闭后不新增记录,已有关闭前记录保留;
/// limit 为保留条数上限,超出时按时间淘汰最旧。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HistorySettings {
    pub enabled: bool,
    pub limit: u32,
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            limit: 20,
        }
    }
}

impl HistorySettings {
    /// limit 钳制到 5–200;布尔无非法值。
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            limit: self.limit.clamp(MIN_HISTORY_LIMIT, MAX_HISTORY_LIMIT),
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

/// 导出记忆(R3/R11/R9):上次格式、目录、质量档位,以及美化参数、是否套用
/// 美化与文件名模板、是否套用模板。后两项是配置精简后保留的普通选项,
/// 默认值与精简前的同名开关一致(都默认关闭)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExportSettings {
    pub last_format: ExportFormat,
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
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            last_format: ExportFormat::Png,
            last_dir: None,
            quality: ExportQuality::High,
            beautify: BeautifyOptions::default(),
            filename_template: String::new(),
            apply_beautify: false,
            use_filename_template: false,
        }
    }
}

impl ExportSettings {
    /// 空白目录按未记录处理;格式/档位由枚举解析保证合法。
    /// 美化参数与模板按各自上限清洗,不改上次格式与目录与布尔选项。
    pub fn sanitized(self) -> Self {
        Self {
            last_format: self.last_format,
            last_dir: self.last_dir.filter(|dir| !dir.trim().is_empty()),
            quality: self.quality,
            beautify: self.beautify.sanitized(),
            filename_template: crate::filename_template::sanitize_template(&self.filename_template),
            ..self
        }
    }

    /// 对话框起始目录:目录已不存在时忽略记忆,避免弹窗定位失败。
    pub fn existing_directory(&self) -> Option<&std::path::Path> {
        let dir = self.last_dir.as_deref()?;
        let path = std::path::Path::new(dir);
        path.is_dir().then_some(path)
    }
}

/// 贴图设置(R9 普通选项):重启后是否恢复上次会话仍存在的贴图。
/// 默认关闭,与精简前的同名开关一致;关闭时保留存储但不恢复。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PinSettings {
    pub restore: bool,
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

/// 录屏开关:默认关闭。关闭时托盘与选区不出现录屏入口。
/// 新安装格式默认 MP4。`fps` 只接受 10/15/30;没选过时为 None,
/// 由录制侧按格式取默认档。旧文件缺格式字段时仍按 GIF 读入,再由修订号迁移。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecordingSettings {
    pub enabled: bool,
    #[serde(default = "legacy_recording_format")]
    pub format: crate::record::RecordFormat,
    /// 用户选定的帧率。缺省或非法值按「未选过」处理,不另开第四档。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
}

fn legacy_recording_format() -> crate::record::RecordFormat {
    crate::record::RecordFormat::Gif
}

impl Default for RecordingSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            format: crate::record::RecordFormat::Mp4,
            fps: None,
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

/// 设置值 + 解析结果:前端据此显示选项并作为切换后的重渲染输入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageInfo {
    pub language: String,
    pub resolved_language: Language,
}

/// R16:托盘可用性状态。托盘构建失败(Linux 桌面缺少 AppIndicator 等)时应用
/// 继续运行,设置窗口据此展示无托盘提示并提供退出入口;状态不持久化,每次
/// 启动以实际构建结果为准。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayState {
    pub available: bool,
    pub message: Option<String>,
}

impl TrayState {
    pub fn available() -> Self {
        Self {
            available: true,
            message: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSettings {
    pub hotkeys: Hotkeys,
    pub hotkey_errors: HotkeyErrors,
    pub autostart: AutostartState,
    pub notice: Option<String>,
    pub annotation_defaults: AnnotationDefaults,
    pub capture: CaptureSettings,
    pub history: HistorySettings,
    pub export: ExportSettings,
    pub pin: PinSettings,
    pub update: UpdateSettings,
    pub recording: RecordingSettings,
    pub region_tools: RegionTools,
    pub tray: TrayState,
    pub language: String,
    pub theme: String,
    pub accent: String,
    pub resolved_language: Language,
}

pub struct SessionState {
    pub hotkeys: Mutex<Hotkeys>,
    pub hotkey_errors: Mutex<HotkeyErrors>,
    pub notice: Mutex<Option<String>>,
    pub autostart_rejection: Mutex<Option<AutostartRejection>>,
    pub annotation_defaults: Mutex<AnnotationDefaults>,
    pub capture: Mutex<CaptureSettings>,
    pub history: Mutex<HistorySettings>,
    pub export: Mutex<ExportSettings>,
    pub pin: Mutex<PinSettings>,
    pub update: Mutex<UpdateSettings>,
    pub recording: Mutex<RecordingSettings>,
    pub region_tools: Mutex<RegionTools>,
    pub last_region: Mutex<Option<LastRegion>>,
    pub tray: Mutex<TrayState>,
    pub language: Mutex<String>,
    pub theme: Mutex<String>,
    pub accent: Mutex<String>,
    pub onboarding_done: Mutex<bool>,
    pub chrome_revision: Mutex<u32>,
}

impl SessionState {
    pub fn from_stored(mut stored: StoredSettings) -> Self {
        migrate_chrome_defaults(&mut stored);
        let recording = stored.recording.sanitized();
        Self {
            hotkeys: Mutex::new(stored.hotkeys),
            hotkey_errors: Mutex::new(HotkeyErrors::default()),
            notice: Mutex::new(None),
            autostart_rejection: Mutex::new(None),
            annotation_defaults: Mutex::new(stored.annotation_defaults.sanitized()),
            capture: Mutex::new(stored.capture.sanitized()),
            history: Mutex::new(stored.history.sanitized()),
            export: Mutex::new(stored.export.sanitized()),
            pin: Mutex::new(stored.pin),
            update: Mutex::new(stored.update),
            recording: Mutex::new(recording),
            region_tools: Mutex::new(stored.region_tools),
            last_region: Mutex::new(stored.last_region.and_then(LastRegion::sanitized)),
            tray: Mutex::new(TrayState::available()),
            language: Mutex::new(sanitize_language(&stored.language)),
            theme: Mutex::new(sanitize_theme(&stored.theme)),
            accent: Mutex::new(sanitize_accent(&stored.accent)),
            onboarding_done: Mutex::new(stored.onboarding_done),
            chrome_revision: Mutex::new(stored.chrome_revision),
        }
    }
}

/// 供选区即时标注(R21)读取当前标注样式默认值;只读克隆,不做平台查询,
/// 不进入启动路径。
pub fn current_annotation_defaults(app: &AppHandle) -> AnnotationDefaults {
    lock(&app.state::<SessionState>().annotation_defaults).clone()
}

/// 供托盘菜单读取当前热键,在 macOS 上显示成系统符号。
pub fn current_hotkeys(app: &AppHandle) -> Hotkeys {
    lock(&app.state::<SessionState>().hotkeys).clone()
}

/// 供截取链路读取延时与采集普通选项(R9);设置变更下一次截取即生效,无需重启。
pub fn current_capture(app: &AppHandle) -> CaptureSettings {
    *lock(&app.state::<SessionState>().capture)
}

/// 供完成路径判断是否写入历史记录(内存值即时生效)。
pub fn current_history(app: &AppHandle) -> HistorySettings {
    *lock(&app.state::<SessionState>().history)
}

/// 供导出路径(预览保存/静默保存)读取上次格式、目录、质量档位与套用选项。
pub fn current_export(app: &AppHandle) -> ExportSettings {
    lock(&app.state::<SessionState>().export).clone()
}

/// 供贴图恢复读取「重启后恢复」普通选项(R9);只在启动恢复路径消费。
pub fn current_pin(app: &AppHandle) -> PinSettings {
    *lock(&app.state::<SessionState>().pin)
}

/// 供启动静默检查读取「启动时检查更新」开关;只读克隆,不做平台查询。
pub fn current_update(app: &AppHandle) -> UpdateSettings {
    *lock(&app.state::<SessionState>().update)
}

/// 供录屏入口读取录屏开关与录制格式(R3):默认关闭,关闭时不出现入口;
/// 格式在每次启动录制前读取,无需重启。
pub fn current_recording(app: &AppHandle) -> RecordingSettings {
    *lock(&app.state::<SessionState>().recording)
}

/// 选区与预览里出现哪些标注工具。工具实现都保留;关闭的只是不放进工具条。
/// 新默认打开箭头、矩形、椭圆、荧光笔、马赛克、文字和取字。
/// 直线/模糊/贴图不再是独立开关:旧 JSON 里的键仍能读入,但界面不展示,
/// 直线跟随箭头、模糊跟随马赛克,贴图固定出现。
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
    /// 旧配置里的直线开关。行为不再读取它。
    pub line: bool,
    /// 旧配置里的模糊开关。行为不再读取它。
    pub blur: bool,
    /// 旧配置里的贴图开关。行为不再读取它。
    pub pin: bool,
    /// 菜单里的取字。
    pub ocr: bool,
    /// 菜单里的识别二维码。
    pub qr: bool,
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
            number: false,
            spotlight: false,
            magnifier: false,
            bubble: false,
            sticker: false,
            erase: false,
            line: false,
            blur: false,
            pin: false,
            ocr: true,
            qr: false,
        }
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
        line: true,
        blur: true,
        pin: true,
        ocr: true,
        qr: true,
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
    }
}

/// 没有修订号时迁移一次:全开的工具改成新默认,仍是 GIF 的格式改成 MP4。
/// 已经不同的组合、以及 WebP/MP4 保持原样。修订号写过之后不再改写。
/// 返回 true 表示这次写入了修订号。
pub fn migrate_chrome_defaults(stored: &mut StoredSettings) -> bool {
    if stored.chrome_revision >= CHROME_REVISION {
        return false;
    }
    if stored.region_tools.is_legacy_all_enabled() {
        stored.region_tools = RegionTools::default();
    }
    if stored.recording.format == crate::record::RecordFormat::Gif {
        stored.recording.format = crate::record::RecordFormat::Mp4;
    }
    stored.chrome_revision = CHROME_REVISION;
    true
}

pub fn current_region_tools(app: &AppHandle) -> RegionTools {
    *lock(&app.state::<SessionState>().region_tools)
}

/// 保存成功后更新导出记忆:扩展名推导出的实际格式、目标目录与本次档位,
/// 写盘失败只影响 notice,不影响已完成的文件写入。
pub fn remember_export(
    app: &AppHandle,
    format: ExportFormat,
    quality: ExportQuality,
    directory: Option<&std::path::Path>,
) {
    let mut next = current_export(app);
    next.last_format = format;
    next.last_dir = directory.map(|dir| dir.to_string_lossy().into_owned());
    next.quality = quality;
    let next = next.sanitized();
    *lock(&app.state::<SessionState>().export) = next;
    let applied = i18n::t("notice.export_remembered");
    persist_settings(app, &applied);
}

/// 保存成功后只更新目录记忆(录制格式不在单帧导出格式表里,不写 last_format)。
pub fn remember_export_directory(app: &AppHandle, directory: Option<&std::path::Path>) {
    let mut next = current_export(app);
    next.last_dir = directory.map(|dir| dir.to_string_lossy().into_owned());
    let next = next.sanitized();
    *lock(&app.state::<SessionState>().export) = next;
    let applied = i18n::t("notice.export_remembered");
    persist_settings(app, &applied);
}

/// 供托盘读取"上次区域"是否存在:决定菜单项可用状态与标签。
pub fn current_last_region(app: &AppHandle) -> Option<LastRegion> {
    *lock(&app.state::<SessionState>().last_region)
}

/// 区域截图成功后覆盖记录并重建托盘菜单(R6),"上次区域"立即直取同一区域;
/// 写盘失败只影响 notice,不丢内存记录。R19:旧 lastRegion 开关按常开语义
/// 移除,记录行为保持开启。
pub fn remember_last_region(app: &AppHandle, region: LastRegion) {
    let Some(region) = region.sanitized() else {
        return;
    };
    *lock(&app.state::<SessionState>().last_region) = Some(region);
    let applied = i18n::t("notice.last_region_saved");
    persist_settings(app, &applied);
    crate::tray::refresh_menu(app);
}

/// 使用时发现记录与当前显示环境无有效交集:清除记录并重建菜单,
/// 让"上次区域"回到禁用+提示状态(缺记录时调用为无操作)。
pub fn forget_last_region(app: &AppHandle) {
    let state = app.state::<SessionState>();
    if lock(&state.last_region).take().is_none() {
        return;
    }
    let applied = i18n::t("notice.last_region_cleared");
    persist_settings(app, &applied);
    crate::tray::refresh_menu(app);
}

/// R16:托盘构建失败后标记为无托盘运行。设置窗口据此常驻展示提示与退出入口;
/// 热键、截取与预览链路保持原样,后续托盘菜单重建自动跳过。
pub fn mark_tray_unavailable(app: &AppHandle, message: String) {
    *lock(&app.state::<SessionState>().tray) = TrayState {
        available: false,
        message: Some(message),
    };
}

pub fn load_from_app(app: &AppHandle) -> StoredSettings {
    load_from_path(&settings_path(app))
}

pub fn load_from_path(path: &std::path::Path) -> StoredSettings {
    match fs::read_to_string(path) {
        Ok(text) => {
            let mut stored: StoredSettings = serde_json::from_str(&text).unwrap_or_default();
            stored.recording = stored.recording.sanitized();
            if migrate_chrome_defaults(&mut stored) {
                let _ = save_to_path(path, &stored);
            }
            stored
        }
        Err(_) => {
            let mut stored = StoredSettings::default();
            stored.language = default_language_setting();
            stored.theme = default_theme_setting();
            stored.accent = default_accent_setting();
            migrate_chrome_defaults(&mut stored);
            stored
        }
    }
}

pub fn save_to_path(path: &std::path::Path, settings: &StoredSettings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let text = serde_json::to_string_pretty(settings).map_err(|error| error.to_string())?;
    fs::write(path, text).map_err(|error| error.to_string())
}

pub fn open_settings(app: &AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("settings") {
        crate::front::reveal(app, &window);
        return Ok(());
    }

    let window = WebviewWindowBuilder::new(
        app,
        "settings",
        WebviewUrl::App("index.html?view=settings".into()),
    )
    .title("Cropmark")
    // R8:宽版设置页 = 左侧分类导航 + 右侧单列独立滚动,宽度约为旧版两倍。
    // 允许调整大小以容纳长文案(本地化提示),下限保住两栏布局。
    .inner_size(960.0, 640.0)
    .min_inner_size(720.0, 520.0)
    .resizable(true)
    .maximizable(false)
    .minimizable(false)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .skip_taskbar(true)
    .always_on_top(false)
    .visible(true)
    .center()
    .build()
    .map_err(|error| error.to_string())?;
    crate::front::reveal(app, &window);
    Ok(())
}

/// 全新配置且尚未看过引导时自动打开一次(R9:引导开关移除,只看是否已关闭过)。
/// 关闭窗口后 `done` 为 true。
pub fn should_auto_open_onboarding(done: bool) -> bool {
    !done
}

/// 当前会话是否还应在托盘安装成功后自动打开引导。
pub fn onboarding_pending(app: &AppHandle) -> bool {
    should_auto_open_onboarding(*lock(&app.state::<SessionState>().onboarding_done))
}

/// 打开(或唤出)引导窗口。按需创建,关闭即销毁,不预建、不常驻。
/// 设置里的「使用帮助」与首次自动打开共用这一扇窗口。
pub fn open_guide_window(app: &AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(crate::front::GUIDE) {
        crate::front::reveal(app, &window);
        return Ok(());
    }

    let window = WebviewWindowBuilder::new(
        app,
        crate::front::GUIDE,
        WebviewUrl::App("index.html?view=guide".into()),
    )
    .title("Cropmark")
    .inner_size(760.0, 600.0)
    .min_inner_size(520.0, 480.0)
    .resizable(true)
    .maximizable(false)
    .minimizable(false)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .skip_taskbar(true)
    .always_on_top(false)
    .visible(true)
    .center()
    .build()
    .map_err(|error| error.to_string())?;
    crate::front::reveal(app, &window);
    Ok(())
}

/// 从设置页重开引导。async 与 `open_history` 同因:窗口构建要泵平台消息,
/// 同步 command 会占住主线程。
#[tauri::command]
pub async fn open_guide(app: AppHandle) -> Result<(), String> {
    open_guide_window(&app)
}

/// 引导窗口关闭(包括中途关闭)后记为已完成。已完成则不再写盘。
/// 写盘失败时回退内存标记,下次启动仍会自动打开;不清除设置页已有提示。
pub fn complete_onboarding(app: &AppHandle) {
    let state = app.state::<SessionState>();
    {
        let mut done = lock(&state.onboarding_done);
        if *done {
            return;
        }
        *done = true;
    }
    let stored = stored_from_state(&state);
    if let Err(error) = save_to_path(&settings_path(app), &stored) {
        *lock(&state.onboarding_done) = false;
        *lock(&state.notice) = Some(i18n::tp(
            "notice.persist_failed",
            &[
                ("applied", &i18n::t("notice.onboarding_applied")),
                ("error", &error),
            ],
        ));
    }
}

/// 供启动与语言切换调用:读取设置值、解析系统语言并写入进程级当前语言。
pub fn apply_language(app: &AppHandle) -> Language {
    let setting = lock(&app.state::<SessionState>().language).clone();
    let resolved = i18n::resolve_setting(&setting);
    i18n::set_language(resolved);
    resolved
}

/// 语言设置值 + 解析结果;各 webview 启动时据此初始化词条语言。
#[tauri::command]
pub fn get_language(app: AppHandle) -> LanguageInfo {
    let state = app.state::<SessionState>();
    let language = lock(&state.language).clone();
    LanguageInfo {
        resolved_language: i18n::resolve_setting(&language),
        language,
    }
}

/// 切换界面语言(R12):写设置并持久化,更新进程级语言,重建托盘菜单,
/// 广播 `language-changed` 让所有已打开窗口即时重渲染;无需重启。
#[tauri::command]
pub fn set_language(app: AppHandle, language: String) -> UiSettings {
    let sanitized = sanitize_language(&language);
    *lock(&app.state::<SessionState>().language) = sanitized;
    // 先切换进程级语言,持久化提示与托盘菜单再按新语言生成。
    apply_language(&app);
    let applied = i18n::t("notice.language_applied");
    persist_settings(&app, &applied);
    // 无托盘提示按新语言刷新(提示在启动时生成,语言切换后不能残留旧语言)。
    {
        let state = app.state::<SessionState>();
        let mut tray = lock(&state.tray);
        if !tray.available {
            tray.message = Some(crate::tray::unavailable_message());
        }
    }
    crate::tray::refresh_menu(&app);
    let info = get_language(app.clone());
    let _ = tauri::Emitter::emit(&app, "language-changed", info);
    snapshot(&app)
}

/// 切换主题与强调色：写入设置并持久化，广播事件让所有窗口即时重绘。
#[tauri::command]
pub fn set_ui_appearance(app: AppHandle, theme: String, accent: String) -> UiSettings {
    let theme = sanitize_theme(&theme);
    let accent = sanitize_accent(&accent);
    {
        let state = app.state::<SessionState>();
        *lock(&state.theme) = theme.clone();
        *lock(&state.accent) = accent.clone();
    }
    let applied = i18n::t("notice.appearance_applied");
    persist_settings(&app, &applied);
    let _ = tauri::Emitter::emit(&app, "theme-changed", theme);
    let _ = tauri::Emitter::emit(&app, "accent-changed", accent);
    snapshot(&app)
}

pub fn snapshot(app: &AppHandle) -> UiSettings {
    let state = app.state::<SessionState>();
    let hotkeys = lock(&state.hotkeys).clone();
    // 热键错误按当前语言解析(存储为词条键,语言切换后不残留旧语言)。
    let hotkey_errors = lock(&state.hotkey_errors).clone().localized();
    let notice = lock(&state.notice).clone();
    let autostart_rejection = lock(&state.autostart_rejection).clone();
    let annotation_defaults = lock(&state.annotation_defaults).clone();
    let capture = *lock(&state.capture);
    let history = *lock(&state.history);
    let export = lock(&state.export).clone();
    let pin = *lock(&state.pin);
    let update = *lock(&state.update);
    let recording = *lock(&state.recording);
    let region_tools = *lock(&state.region_tools);
    let tray = lock(&state.tray).clone();
    let language = lock(&state.language).clone();
    let theme = lock(&state.theme).clone();
    let accent = lock(&state.accent).clone();
    let resolved_language = i18n::resolve_setting(&language);
    UiSettings {
        hotkeys,
        hotkey_errors,
        autostart: autostart::merge_autostart_ui(autostart::current_state(), autostart_rejection),
        notice,
        annotation_defaults,
        capture,
        history,
        export,
        pin,
        update,
        recording,
        region_tools,
        tray,
        language,
        theme,
        accent,
        resolved_language,
    }
}

#[tauri::command]
pub fn get_ui_settings(app: AppHandle) -> UiSettings {
    snapshot(&app)
}

#[tauri::command]
pub fn set_hotkey(app: AppHandle, mode: CaptureMode, accelerator: String) -> UiSettings {
    let mut hotkeys = lock(&app.state::<SessionState>().hotkeys).clone();
    hotkeys.set(mode, accelerator);
    // 先写入会话再落盘,托盘上的符号和重启后读到的是同一次修改。
    hotkeys::apply_to_app(&app, &hotkeys);
    let applied = i18n::t("notice.hotkey_applied");
    persist_settings(&app, &applied);
    crate::tray::refresh_menu(&app);
    snapshot(&app)
}

/// R8:设置/清除剪贴板贴图全局快捷键(空串清除绑定)。默认未绑定,未绑定时
/// 不注册也不报错;非法/冲突组合与既有热键一致地保存并展示可见错误。
#[tauri::command]
pub fn set_pin_clipboard_hotkey(app: AppHandle, accelerator: String) -> UiSettings {
    let mut hotkeys = lock(&app.state::<SessionState>().hotkeys).clone();
    hotkeys.set_pin_clipboard(accelerator);
    hotkeys::apply_to_app(&app, &hotkeys);
    let applied = i18n::t("notice.hotkey_applied");
    persist_settings(&app, &applied);
    crate::tray::refresh_menu(&app);
    snapshot(&app)
}

#[tauri::command]
pub fn set_autostart_enabled(app: AppHandle, enabled: bool) -> UiSettings {
    let result = autostart::set_enabled(enabled);
    *lock(&app.state::<SessionState>().autostart_rejection) =
        autostart::remember_autostart_result(&result);
    let mut ui = snapshot(&app);
    ui.autostart = result;
    ui
}

#[tauri::command]
pub fn set_annotation_defaults(app: AppHandle, defaults: AnnotationDefaults) -> UiSettings {
    *lock(&app.state::<SessionState>().annotation_defaults) = defaults.sanitized();
    let applied = i18n::t("notice.style_applied");
    persist_settings(&app, &applied);
    snapshot(&app)
}

/// 美化参数、套用开关、文件名模板与模板启用项(R3/R11/R9)。不改上次格式、
/// 目录与质量档位。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportAppearance {
    pub beautify: BeautifyOptions,
    pub filename_template: String,
    /// 复制/保存/静默复制是否套用美化;与模板启用项都是普通选项(默认关闭)。
    #[serde(default)]
    pub apply_beautify: bool,
    #[serde(default)]
    pub use_filename_template: bool,
}

#[tauri::command]
pub fn set_export_appearance(app: AppHandle, appearance: ExportAppearance) -> UiSettings {
    {
        let state = app.state::<SessionState>();
        let mut export = lock(&state.export).clone();
        export.beautify = appearance.beautify;
        export.filename_template = appearance.filename_template;
        export.apply_beautify = appearance.apply_beautify;
        export.use_filename_template = appearance.use_filename_template;
        *lock(&state.export) = export.sanitized();
    }
    let applied = i18n::t("notice.export_remembered");
    persist_settings(&app, &applied);
    emit_export_appearance(&app);
    snapshot(&app)
}

fn emit_export_appearance(app: &AppHandle) {
    let _ = app.emit("export-appearance-changed", ());
}

/// 设置「重启后恢复贴图」普通选项(R9);只影响下次启动的恢复路径。
#[tauri::command]
pub fn set_pin_settings(app: AppHandle, settings: PinSettings) -> UiSettings {
    *lock(&app.state::<SessionState>().pin) = settings;
    let applied = i18n::t("notice.pin_applied");
    persist_settings(&app, &applied);
    snapshot(&app)
}

/// 设置「启动时检查更新」开关;只影响下次启动的静默检查,
/// 托盘与设置页的手动检查不受该开关门控。
#[tauri::command]
pub fn set_update_settings(app: AppHandle, settings: UpdateSettings) -> UiSettings {
    *lock(&app.state::<SessionState>().update) = settings;
    let applied = i18n::t("notice.update_applied");
    persist_settings(&app, &applied);
    snapshot(&app)
}

/// 选区工具开关。下一次截图和已经打开的预览按新值显示,工具实现不删除。
#[tauri::command]
pub fn set_region_tools(app: AppHandle, tools: RegionTools) -> UiSettings {
    *lock(&app.state::<SessionState>().region_tools) = tools;
    let applied = i18n::t("notice.region_tools_applied");
    persist_settings(&app, &applied);
    snapshot(&app)
}

/// 设置录屏开关与录制格式(R3):开关默认关闭;入口(托盘/选区)按当前值
/// 门控,无需重启。托盘菜单按新开关立即重建(与采集设置同语义),选区入口
/// 与录制启动在打开/开始时读取当前值与格式。
#[tauri::command]
pub fn set_recording_settings(app: AppHandle, settings: RecordingSettings) -> UiSettings {
    *lock(&app.state::<SessionState>().recording) = settings.sanitized();
    let applied = i18n::t("notice.recording_applied");
    persist_settings(&app, &applied);
    crate::tray::refresh_menu(&app);
    snapshot(&app)
}

/// 设置延时与采集普通选项;内存值立即生效(下一次截取起),随 persist_settings
/// 写盘,并按新设置重建托盘菜单(多屏全屏行为决定菜单结构)。不写回已删除的
/// 完成动作与自动复制。
#[tauri::command]
pub fn set_capture_settings(app: AppHandle, settings: CaptureSettings) -> UiSettings {
    *lock(&app.state::<SessionState>().capture) = settings.sanitized();
    let applied = i18n::t("notice.capture_applied");
    persist_settings(&app, &applied);
    crate::tray::refresh_menu(&app);
    snapshot(&app)
}

/// 设置历史开关与上限;上限调低时异步裁剪最旧记录,不阻塞设置窗口。
#[tauri::command]
pub fn set_history_settings(app: AppHandle, settings: HistorySettings) -> UiSettings {
    let next = settings.sanitized();
    *lock(&app.state::<SessionState>().history) = next;
    let applied = i18n::t("notice.history_applied");
    persist_settings(&app, &applied);
    crate::history::prune_async(&app, next.limit);
    snapshot(&app)
}

fn stored_from_state(state: &SessionState) -> StoredSettings {
    StoredSettings {
        hotkeys: lock(&state.hotkeys).clone(),
        annotation_defaults: lock(&state.annotation_defaults).clone(),
        capture: *lock(&state.capture),
        history: *lock(&state.history),
        export: lock(&state.export).clone(),
        pin: *lock(&state.pin),
        update: *lock(&state.update),
        recording: *lock(&state.recording),
        region_tools: *lock(&state.region_tools),
        last_region: *lock(&state.last_region),
        language: lock(&state.language).clone(),
        theme: lock(&state.theme).clone(),
        accent: lock(&state.accent).clone(),
        onboarding_done: *lock(&state.onboarding_done),
        chrome_revision: *lock(&state.chrome_revision),
    }
}

fn persist_settings(app: &AppHandle, applied: &str) {
    let state = app.state::<SessionState>();
    let stored = stored_from_state(&state);
    match save_to_path(&settings_path(app), &stored) {
        Ok(()) => {
            if let Some(ctx) = crate::context::get() {
                ctx.replace_settings(stored.clone());
            }
            log::info!("settings persisted");
            *lock(&state.notice) = None;
        }
        Err(error) => {
            log::warn!("settings persist failed kind=io");
            *lock(&state.notice) = Some(i18n::tp(
                "notice.persist_failed",
                &[("applied", applied), ("error", &error)],
            ));
        }
    }
}

fn settings_path(app: &AppHandle) -> PathBuf {
    if let Some(ctx) = crate::context::get() {
        return ctx.paths.settings_file();
    }
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("settings.json")
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
            },
            history: HistorySettings {
                enabled: false,
                limit: 50,
            },
            export: ExportSettings {
                last_format: ExportFormat::Jpeg,
                last_dir: Some("C:/shots".into()),
                quality: ExportQuality::Low,
                beautify: BeautifyOptions {
                    preset: "ink".into(),
                    padding: 12,
                    radius: 6,
                    shadow: false,
                },
                filename_template: "shot_{mode}_{seq}".into(),
                apply_beautify: true,
                use_filename_template: true,
            },
            pin: PinSettings { restore: true },
            update: UpdateSettings {
                check_on_startup: false,
            },
            recording: RecordingSettings {
                enabled: true,
                format: crate::record::RecordFormat::Mp4,
                fps: None,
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
            onboarding_done: true,
            chrome_revision: CHROME_REVISION,
        };
        save_to_path(&path, &stored).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("autostart"));
        assert!(!text.contains("autoCopy"));
        assert!(!text.contains("finishAction"));
        // R9:旧功能开关与标注工具开关不再进入持久化结构。
        assert!(!text.contains("\"features\""));
        assert!(!text.contains("\"toggles\""));
        assert!(!text.contains("\"annotationTools\""));
        // 五项普通选项按各自结构以 camelCase 持久化。
        assert!(text.contains("\"captureCursor\""));
        assert!(text.contains("\"multiMonitor\""));
        assert!(text.contains("\"applyBeautify\""));
        assert!(text.contains("\"useFilenameTemplate\""));
        assert!(text.contains("\"restore\""));
        let loaded = load_from_path(&path);
        assert_eq!(loaded.hotkeys.region, "Ctrl+Alt+R");
        assert_eq!(loaded.hotkeys.pin_clipboard, "Ctrl+Alt+P");
        assert_eq!(loaded.annotation_defaults.color, "#2563eb");
        assert_eq!(loaded.annotation_defaults.width, Some(5.0));
        assert_eq!(loaded.annotation_defaults.text_size, Some(22.0));
        assert_eq!(loaded.annotation_defaults.number_start, 5);
        assert_eq!(loaded.capture.delay_seconds, 5);
        assert!(loaded.capture.capture_cursor);
        assert!(!loaded.capture.multi_monitor);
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
        let rewritten = stored_from_state(&SessionState::from_stored(parsed));
        assert!(!rewritten.update.check_on_startup);
    }

    #[test]
    fn ordinary_options_keep_the_old_switch_defaults() {
        let capture = CaptureSettings::default();
        assert_eq!(capture.delay_seconds, 0);
        assert!(!capture.capture_cursor);
        assert!(capture.multi_monitor);
        let export = ExportSettings::default();
        assert!(!export.apply_beautify);
        assert!(!export.use_filename_template);
        assert!(!PinSettings::default().restore);
        // 录屏开关默认关闭。新安装格式是 MP4,帧率未单独选过。
        assert!(!RecordingSettings::default().enabled);
        assert_eq!(
            RecordingSettings::default().format,
            crate::record::RecordFormat::Mp4
        );
        assert_eq!(RecordingSettings::default().fps, None);
    }

    #[test]
    fn recording_setting_roundtrips_and_defaults_to_disabled() {
        let missing: StoredSettings = serde_json::from_str("{}").unwrap();
        assert!(!missing.recording.enabled);
        // 整段 recording 缺失时用新默认 MP4;启动迁移不会把它改回 GIF。
        assert_eq!(missing.recording.format, crate::record::RecordFormat::Mp4);
        // 旧文件只有 enabled(格式字段加入前):字段默认仍是 GIF,交给修订号迁移。
        let legacy: StoredSettings =
            serde_json::from_str(r#"{"recording":{"enabled":true}}"#).unwrap();
        assert!(legacy.recording.enabled);
        assert_eq!(legacy.recording.format, crate::record::RecordFormat::Gif);
        let parsed: StoredSettings =
            serde_json::from_str(r#"{"recording":{"enabled":true,"format":"webp"}}"#).unwrap();
        assert!(parsed.recording.enabled);
        assert_eq!(parsed.recording.format, crate::record::RecordFormat::Webp);
        let serialized = serde_json::to_value(parsed.recording).unwrap();
        assert_eq!(serialized["enabled"], true);
        assert_eq!(serialized["format"], "webp");
        let rewritten = stored_from_state(&SessionState::from_stored(parsed));
        assert!(rewritten.recording.enabled);
        assert_eq!(
            rewritten.recording.format,
            crate::record::RecordFormat::Webp
        );
        let text = serde_json::to_string(&rewritten).unwrap();
        assert!(
            text.contains("\"recording\":{\"enabled\":true,\"format\":\"webp\"}"),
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
            r#"{"toggles":{"pinRestore":true,"captureCursor":true,"multiMonitor":false,"exportBeautify":true,"filenameTemplate":true},"annotationTools":{"rect":false,"spotlight":true},"features":{"pinEntry":false}}"#,
        )
        .unwrap();
        let rewritten = stored_from_state(&SessionState::from_stored(legacy));
        let text = serde_json::to_string(&rewritten).unwrap();
        // 旧键整组废弃:写回后文件里只剩新结构。
        assert!(!text.contains("\"toggles\""));
        assert!(!text.contains("\"annotationTools\""));
        assert!(!text.contains("\"features\""));
        assert!(text.contains("\"pin\""));
        // 旧开关值不迁移,普通选项保持各自默认。
        assert!(!rewritten.pin.restore);
        assert!(!rewritten.capture.capture_cursor);
        assert!(rewritten.capture.multi_monitor);
        assert!(!rewritten.export.apply_beautify);
        assert!(!rewritten.export.use_filename_template);
    }

    #[test]
    fn set_autostart_uses_set_enabled_result_not_blank_live_query() {
        let result = autostart::map_platform_status(autostart::PlatformStatus::Denied(
            "access denied".into(),
        ));
        let stored = autostart::remember_autostart_result(&result);
        let live = autostart::map_platform_status(autostart::PlatformStatus::NotRegistered);
        let merged = autostart::merge_autostart_ui(live, stored.clone());
        let mut ui = UiSettings {
            hotkeys: Hotkeys::default(),
            hotkey_errors: HotkeyErrors::default(),
            autostart: merged,
            notice: None,
            annotation_defaults: AnnotationDefaults::default(),
            capture: CaptureSettings::default(),
            history: HistorySettings::default(),
            export: ExportSettings::default(),
            pin: PinSettings::default(),
            update: UpdateSettings::default(),
            recording: RecordingSettings::default(),
            region_tools: RegionTools::default(),
            tray: TrayState::available(),
            language: i18n::SYSTEM_LANGUAGE.to_string(),
            theme: DEFAULT_THEME.to_string(),
            accent: DEFAULT_ACCENT.to_string(),
            resolved_language: Language::ZhCn,
        };
        ui.autostart = result.clone();
        assert!(!ui.autostart.enabled);
        assert_eq!(ui.autostart.message, result.message);
        assert!(ui.autostart.message.as_deref().unwrap().contains("拒绝"));
        // R9:设置页载荷不再暴露功能开关与标注工具表;五项普通选项随所属结构返回。
        let serialized = serde_json::to_value(&ui).unwrap();
        assert!(serialized.get("toggles").is_none());
        assert!(serialized.get("annotationTools").is_none());
        assert_eq!(serialized["capture"]["captureCursor"], false);
        assert_eq!(serialized["capture"]["multiMonitor"], true);
        assert_eq!(serialized["export"]["applyBeautify"], false);
        assert_eq!(serialized["export"]["useFilenameTemplate"], false);
        assert_eq!(serialized["pin"]["restore"], false);
    }

    #[test]
    fn capture_defaults_are_immediate() {
        let capture = CaptureSettings::default();
        assert_eq!(capture.delay_seconds, 0);
        assert_eq!(capture.delay_ms(), 0);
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
        assert_eq!(history.sanitized(), history);
    }

    #[test]
    fn history_sanitize_clamps_limit_into_range() {
        let low = HistorySettings {
            enabled: false,
            limit: 1,
        }
        .sanitized();
        assert_eq!(low.limit, MIN_HISTORY_LIMIT);
        assert!(!low.enabled);
        let high = HistorySettings {
            enabled: true,
            limit: 9_999,
        }
        .sanitized();
        assert_eq!(high.limit, MAX_HISTORY_LIMIT);
        let exact = HistorySettings {
            enabled: true,
            limit: MAX_HISTORY_LIMIT,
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
            last_dir: Some("   ".into()),
            quality: ExportQuality::Medium,
            beautify: BeautifyOptions {
                preset: "missing".into(),
                padding: 9_999,
                radius: 9_999,
                shadow: true,
            },
            filename_template: "  a\nb  ".into(),
            apply_beautify: true,
            use_filename_template: true,
        }
        .sanitized();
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
    fn tray_defaults_to_available_without_message() {
        let tray = TrayState::available();
        assert!(tray.available);
        assert_eq!(tray.message, None);
    }

    #[test]
    fn tray_state_serializes_for_settings_window() {
        let serialized = serde_json::to_value(TrayState {
            available: false,
            message: Some("当前桌面环境未提供托盘".into()),
        })
        .unwrap();
        assert_eq!(serialized["available"], false);
        assert_eq!(serialized["message"], "当前桌面环境未提供托盘");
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
    fn language_info_reports_setting_and_resolution() {
        let info = LanguageInfo {
            language: "system".into(),
            resolved_language: i18n::resolve_setting("system"),
        };
        let serialized = serde_json::to_value(&info).unwrap();
        assert_eq!(serialized["language"], "system");
        assert!(
            serialized["resolvedLanguage"] == "zh-CN" || serialized["resolvedLanguage"] == "en"
        );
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

        let state = SessionState::from_stored(StoredSettings {
            onboarding_done: true,
            ..StoredSettings::default()
        });
        assert!(*lock(&state.onboarding_done));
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
            line: true,
            blur: true,
            pin: true,
            ocr: true,
            qr: true,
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
                && tools.ocr
        );
        assert!(
            !tools.number
                && !tools.spotlight
                && !tools.magnifier
                && !tools.bubble
                && !tools.sticker
                && !tools.erase
                && !tools.qr
        );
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
            }
            .sanitized()
            .fps,
            Some(15)
        );
    }
}
