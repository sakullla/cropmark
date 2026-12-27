//! 录屏共享基础类型（供 settings、capture、media、record 共同依赖，避免循环依赖）。

use serde::{Deserialize, Serialize};

use crate::error::CaptureError;
use crate::geometry::MonitorGeom;
use crate::i18n;

/// 默认目标帧率:固定帧率抓帧,与现有平台单帧抓取 API 的能力一致。
pub const DEFAULT_FPS: u32 = 10;
/// 单次录制上限(毫秒,墙钟活跃时长):30 分钟。到时自动停止并保留已完成内容。
pub const MAX_RECORDING_MS: u64 = 30 * 60 * 1000;
/// 默认录制质量（对应 ExportQuality::High = 90）。
pub const DEFAULT_RECORD_QUALITY: u8 = 90;

/// 录制产物格式。停止后保存按该格式给出扩展名与对话框过滤器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordFormat {
    Gif,
    Webp,
    Mp4,
}

impl RecordFormat {
    /// 规范扩展名;保存对话框按它过滤。
    pub fn extension(self) -> &'static str {
        match self {
            Self::Gif => "gif",
            Self::Webp => "webp",
            Self::Mp4 => "mp4",
        }
    }

    /// 展示名(GIF/WebP/MP4 为通用写法,不随界面语言变化)。
    pub fn label(self) -> &'static str {
        match self {
            Self::Gif => "GIF",
            Self::Webp => "WebP",
            Self::Mp4 => "MP4",
        }
    }
}

/// 屏幕物理像素矩形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl ScreenRect {
    pub fn intersects(self, other: Self) -> bool {
        self.width > 0
            && self.height > 0
            && other.width > 0
            && other.height > 0
            && self.x < other.x + other.width
            && self.x + self.width > other.x
            && self.y < other.y + other.height
            && self.y + self.height > other.y
    }
}

/// 录制区域:显示器整屏物理帧内的偏移与尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl RecordRegion {
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// MP4/H.264 把宽高向下收成偶数,其余格式保持原样。不做尺寸上限校验。
    pub fn adjusted_for_format(self, format: RecordFormat) -> Self {
        match format {
            RecordFormat::Mp4 => Self {
                width: self.width & !1,
                height: self.height & !1,
                ..self
            },
            _ => self,
        }
    }

    /// MP4/H.264 要求宽高为偶数:向下取整到偶数,其余格式保持原样。
    /// 校验失败返回 `RecordError::Region`。
    pub fn for_format(self, format: RecordFormat) -> Result<Self, RecordError> {
        let region = self.adjusted_for_format(format);
        validate_region(format, region)?;
        Ok(region)
    }
}

/// GIF 帧尺寸上限(格式本身为 u16)。
pub const GIF_MAX_EDGE: u32 = u16::MAX as u32;
/// WebP 画布上限(24 位宽高减一)。
pub const WEBP_MAX_EDGE: u32 = 16383;
/// H.264/openh264 的尺寸上限:长边 3840、短边 2160。
pub const MP4_MAX_EDGE: u32 = 3840;
pub const MP4_MAX_OTHER_EDGE: u32 = 2160;

/// 按格式校验区域:大于 0,且不超出对应编码器的尺寸上限。
pub fn validate_region(format: RecordFormat, region: RecordRegion) -> Result<(), RecordError> {
    if region.width == 0 || region.height == 0 {
        return Err(RecordError::Region);
    }
    let longest = region.width.max(region.height);
    let shortest = region.width.min(region.height);
    let fits = match format {
        RecordFormat::Gif => longest <= GIF_MAX_EDGE,
        RecordFormat::Webp => longest <= WEBP_MAX_EDGE,
        RecordFormat::Mp4 => longest <= MP4_MAX_EDGE && shortest <= MP4_MAX_OTHER_EDGE,
    };
    if fits {
        Ok(())
    } else {
        Err(RecordError::Region)
    }
}

/// 录制配置。`quality` 复用现有导出质量档位的编码值(1–100)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordConfig {
    pub format: RecordFormat,
    pub fps: u32,
    pub quality: u8,
    pub max_duration_ms: u64,
    pub capture_cursor: bool,
    pub highlight_clicks: bool,
    pub show_keystrokes: bool,
}

impl Default for RecordConfig {
    fn default() -> Self {
        Self {
            format: RecordFormat::Gif,
            fps: DEFAULT_FPS,
            quality: DEFAULT_RECORD_QUALITY,
            max_duration_ms: MAX_RECORDING_MS,
            capture_cursor: true,
            highlight_clicks: false,
            show_keystrokes: false,
        }
    }
}

impl RecordConfig {
    /// 帧率钳制到 1–60,质量钳制到 1–100,上限钳制到 30 分钟。
    pub fn sanitized(self) -> Self {
        Self {
            fps: self.fps.clamp(1, 60),
            quality: self.quality.clamp(1, 100),
            max_duration_ms: self.max_duration_ms.clamp(1, MAX_RECORDING_MS),
            ..self
        }
    }
}

/// 录制错误。`user_message` 生成当前语言的用户可见文案。
#[derive(Debug, Clone)]
pub enum RecordError {
    /// 抓帧失败(权限/平台/越界等),沿用采集链路已有文案。
    Capture(CaptureError),
    /// 编码失败,停止本次录制;detail 为编码器原始原因。
    Encode(String),
    /// 临时文件读写失败。
    TempIo(String),
    /// 没有产生任何帧。
    Empty,
    /// 没有可操作的录制会话(已结束或不存在)。
    NotRunning,
    /// 区域无效或超出所选格式的尺寸上限。
    Region,
    /// 录制线程无法启动或异常退出。
    Thread,
}

impl RecordError {
    pub fn user_message(&self) -> String {
        match self {
            Self::Capture(error) => error.user_message(),
            Self::Encode(detail) => i18n::tp("error.record.encode", &[("detail", detail)]),
            Self::TempIo(detail) => i18n::tp("error.record.temp_io", &[("detail", detail)]),
            Self::Empty => i18n::t("error.record.empty"),
            Self::NotRunning => i18n::t("error.record.not_running"),
            Self::Region => i18n::t("error.record.region"),
            Self::Thread => i18n::t("error.record.thread"),
        }
    }
}

/// 原生录屏 HUD 的几何规划（R6：零静默内缩）。
pub mod native_chrome {
    use super::{MonitorGeom, RecordRegion, ScreenRect};

    /// 边框厚度（逻辑像素），与 `ui::record::border::BORDER_THICKNESS` 对齐。
    pub const BORDER_LOGICAL: f64 = 3.0;
    /// 标注工具行高度（逻辑像素），与 `BorderView` 工具栏对齐。
    pub const TOOLBAR_HEIGHT_LOGICAL: f64 = 34.0;
    /// 工具行上下的空隙（逻辑像素）。
    pub const TOOLBAR_GAP_LOGICAL: f64 = 4.0;
    /// 底部操作提示占用的高度（逻辑像素）。
    pub const HINT_HEIGHT_LOGICAL: f64 = 28.0;
    /// 控制条宽高与边距（逻辑像素），与 `ui::record` 的录制紧凑控制窗一致。
    pub const CONTROL_WIDTH_LOGICAL: f64 = 420.0;
    pub const CONTROL_HEIGHT_LOGICAL: f64 = 140.0;
    /// 放置控制条时为展开态预留的高度；录制中展开也不进入捕获矩形。
    pub const CONTROL_PLACEMENT_HEIGHT_LOGICAL: f64 = 248.0;
    pub const CONTROL_MARGIN_LOGICAL: f64 = 8.0;

    /// 显示器物理像素坐标下的原生 chrome 布局。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct NativeChromePlan {
        /// 用户确认/看到的矩形（标注坐标系原点与捕获区一致）。
        pub display: RecordRegion,
        /// worker 实际裁剪的矩形：保留用户框选区域（仅偶数像素对齐，无静默内缩）。
        pub capture: RecordRegion,
        /// 边框覆盖层屏幕矩形（含显示器原点）：向外扩展紧贴捕获区外缘（钳制在显示器内）。
        pub overlay: ScreenRect,
        /// 控制条屏幕矩形（含显示器原点）：优先外置在捕获区四侧之外。
        pub control: ScreenRect,
        /// 控制条是否因全屏/贴边不得不落在捕获区内部（支持防录屏的平台仍不入镜）。
        pub control_inside: bool,
    }

    fn px(logical: f64, scale: f64) -> i32 {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        ((logical * scale).round() as i32).max(1)
    }

    fn even(value: i32) -> i32 {
        value & !1
    }

    pub fn plan(display: RecordRegion, monitor: &MonitorGeom) -> Option<NativeChromePlan> {
        let mon_w = i32::try_from(monitor.physical_width).ok()?;
        let mon_h = i32::try_from(monitor.physical_height).ok()?;
        if mon_w <= 0 || mon_h <= 0 {
            return None;
        }
        let x = i32::try_from(display.x).ok()?;
        let y = i32::try_from(display.y).ok()?;
        let w = i32::try_from(display.width).ok()?;
        let h = i32::try_from(display.height).ok()?;
        if x < 0
            || y < 0
            || w <= 0
            || h <= 0
            || x.saturating_add(w) > mon_w
            || y.saturating_add(h) > mon_h
        {
            return None;
        }
        let capture_w = even(w);
        let capture_h = even(h);
        if capture_w < 2 || capture_h < 2 {
            return None;
        }
        let capture = RecordRegion::new(
            u32::try_from(x).ok()?,
            u32::try_from(y).ok()?,
            u32::try_from(capture_w).ok()?,
            u32::try_from(capture_h).ok()?,
        );

        let scale = monitor.scale;
        let border = px(BORDER_LOGICAL, scale);
        let pad_left = border.min(x);
        let pad_top = border.min(y);
        let pad_right = border.min((mon_w - (x + capture_w)).max(0));
        let pad_bottom = border.min((mon_h - (y + capture_h)).max(0));
        let ox = x - pad_left;
        let oy = y - pad_top;
        let ow = capture_w + pad_left + pad_right;
        let oh = capture_h + pad_top + pad_bottom;
        let overlay = ScreenRect {
            x: monitor.physical_x.saturating_add(ox),
            y: monitor.physical_y.saturating_add(oy),
            width: ow,
            height: oh,
        };

        let control_w = px(CONTROL_WIDTH_LOGICAL, scale).min(mon_w);
        let control_h = px(CONTROL_HEIGHT_LOGICAL, scale).min(mon_h);
        let placement_h = px(CONTROL_PLACEMENT_HEIGHT_LOGICAL, scale);
        let margin = px(CONTROL_MARGIN_LOGICAL, scale);

        let below_space = mon_h - (oy + oh);
        let above_space = oy;
        let right_space = mon_w - (ox + ow);
        let left_space = ox;
        let centered_x = (x + (capture_w - control_w) / 2).clamp(0, (mon_w - control_w).max(0));
        let clamped_y = y.clamp(0, (mon_h - control_h).max(0));

        let (control_x, control_y, control_inside) = if below_space >= placement_h + margin {
            (centered_x, oy + oh + margin, false)
        } else if above_space >= placement_h + margin {
            (centered_x, oy - control_h - margin, false)
        } else if below_space >= control_h + margin {
            (centered_x, oy + oh + margin, false)
        } else if above_space >= control_h + margin {
            (centered_x, oy - control_h - margin, false)
        } else if right_space >= control_w + margin {
            (ox + ow + margin, clamped_y, false)
        } else if left_space >= control_w + margin {
            (ox - control_w - margin, clamped_y, false)
        } else {
            (centered_x, (y + capture_h - control_h - margin).max(0), true)
        };
        let control_x = control_x.clamp(0, (mon_w - control_w).max(0));
        let control_y = control_y.clamp(0, (mon_h - control_h).max(0));
        let control = ScreenRect {
            x: monitor.physical_x.saturating_add(control_x),
            y: monitor.physical_y.saturating_add(control_y),
            width: control_w,
            height: control_h,
        };
        Some(NativeChromePlan {
            display,
            capture,
            overlay,
            control,
            control_inside,
        })
    }

    /// 标注坐标从确认矩形平移到捕获矩形需要的原点差。
    pub fn annotation_inset(plan: &NativeChromePlan) -> (i32, i32) {
        (
            plan.capture.x as i32 - plan.display.x as i32,
            plan.capture.y as i32 - plan.display.y as i32,
        )
    }
}
