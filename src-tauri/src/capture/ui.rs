use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use std::sync::Mutex;
use std::time::Duration;

use super::buffer::{fit_display, Frame};
use super::error::CaptureError;
use super::geometry::MonitorGeom;
use super::windows_list::ListedWindow;
use crate::annotate::Annotation;
use crate::hotkeys::CaptureMode;
use crate::i18n;

pub const OVERLAY: &str = "overlay";
pub const PREVIEW: &str = "preview";
pub const DELAY: &str = "capture-delay";
pub const ERROR: &str = "capture-error";
pub const SETTINGS: &str = "settings";
pub const HISTORY: &str = "history";
pub const GUIDE: &str = "guide";
pub const HUB: &str = "hub";
pub const TOAST: &str = "toast";
pub const QUICK_ACCESS: &str = "quick-access";

pub(crate) const TOAST_WIDTH: f64 = 320.0;
// 三行结果句。两行会把长截图失败提示的后半句操作说明裁掉。
pub(crate) const TOAST_HEIGHT: f64 = 62.0;
pub(crate) const TOAST_MARGIN: f64 = 32.0;
pub(crate) const TOAST_DURATION: Duration = Duration::from_millis(1800);

/// 预览窗最小尺寸:保证工具条与画布基本可用(ADR-6)。
pub(crate) const PREVIEW_MIN_WIDTH: f64 = 480.0;
pub(crate) const PREVIEW_MIN_HEIGHT: f64 = 360.0;

/// 覆盖层载荷 JPEG 的长边上限(等比缩放,只决定传输分辨率)。
const OVERLAY_PAYLOAD_MAX_EDGE: u32 = 1280;

/// 最近一次 toast 的来源:词条键+参数可按当前语言重新解析(语言切换后
/// 重拉仍显示正确文案);不透明系统文案按原样保留。
#[derive(Debug, Clone)]
struct ToastRecord {
    source: ToastSource,
    tone: crate::ui::toast::ToastTone,
    action: Option<crate::ui::toast::ToastAction>,
}

#[derive(Debug, Clone)]
enum ToastSource {
    Key {
        key: String,
        params: Vec<(String, String)>,
    },
    Text(String),
}

impl ToastSource {
    fn resolve(&self) -> String {
        match self {
            Self::Key { key, params } => {
                let borrowed: Vec<(&str, &str)> = params
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str()))
                    .collect();
                i18n::tp(key, &borrowed)
            }
            Self::Text(text) => text.clone(),
        }
    }
}

impl ToastRecord {
    fn to_payload(&self) -> crate::ui::toast::ToastPayload {
        crate::ui::toast::ToastPayload {
            message: self.source.resolve().trim().to_owned(),
            tone: self.tone,
            action: self.action.clone(),
        }
    }
}

static LAST_TOAST: Mutex<Option<ToastRecord>> = Mutex::new(None);

pub use crate::ui::toast::{ToastAction, ToastPayload, ToastTone};

/// 按已知词条键直接给出显式语义级别，避免依赖本地化文本关键词猜测。
pub fn tone_for_key(key: &str) -> ToastTone {
    if key.starts_with("error.")
        || matches!(
            key,
            "toast.copy_failed"
                | "toast.color_copy_failed"
                | "toast.capture_expired"
                | "toast.history_write_failed"
                | "toast.pin_persist_failed"
                | "toast.pin_index_failed"
        )
    {
        return ToastTone::Danger;
    }
    if matches!(
        key,
        "toast.cursor_unavailable"
            | "toast.scroll_no_change"
            | "toast.scroll_no_change.horizontal"
            | "toast.scroll_limit"
            | "toast.scroll_limit.horizontal"
            | "toast.cancel_in_progress"
            | "toast.screen_permission_waiting"
            | "toast.recording_busy"
            | "toast.recording_auto_stopped"
            | "toast.recording_discarded"
            | "toast.last_region_missing"
            | "toast.last_region_out_of_range"
            | "overlay.notice.workspace_unavailable"
            | "clipboard.hint.truncated"
            | "toast.reveal_missing"
            | "toast.reveal_failed"
            | "toast.drag_out_unsupported"
    ) {
        return ToastTone::Warning;
    }
    if matches!(
        key,
        "toast.copied"
            | "toast.copied_file"
            | "toast.color_copied"
            | "toast.saved"
            | "toast.quick_saved"
            | "toast.pinned"
            | "toast.ocr_copied"
            | "toast.recording_started"
    ) {
        return ToastTone::Success;
    }
    ToastTone::Info
}

/// R24:Web 覆盖层能力子集。只携带覆盖层实际会消费的能力(Wayland 的标注
/// 入口/提示据此渲染);新增字段不影响旧前端——前端按结构类型读取已知字段,
/// 未知字段天然忽略,不要求与后端同版本。R19:旧入口开关已按常开语义移除,
/// 可挂载的浮层能力固定为全开,仅在确实挂不上工作区动作时为 `unhosted`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayCapabilities {
    /// 选区即时标注:旧开关移除后保持开启。
    pub inline_annotation: bool,
    /// 网页浮层能否挂上复制/保存/贴图/取字/二维码/进一步编辑。能挂上时为 true。
    pub workspace_actions: bool,
    pub copy: bool,
    pub save: bool,
    pub pin: bool,
    pub ocr: bool,
    pub qr: bool,
}

impl OverlayCapabilities {
    /// 网页浮层可挂全部工作区动作与即时标注(R19:固定全开)。
    pub fn hosted() -> Self {
        Self {
            inline_annotation: true,
            workspace_actions: true,
            copy: true,
            save: true,
            pin: true,
            ocr: true,
            qr: true,
        }
    }

    /// 浮层确实挂不上工作区动作时的能力说明(R8);R19 后仅测试用来描述该分支。
    #[cfg(test)]
    pub fn unhosted() -> Self {
        Self {
            inline_annotation: false,
            workspace_actions: false,
            copy: false,
            save: false,
            pin: false,
            ocr: false,
            qr: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayPayload {
    pub mode: CaptureMode,
    pub png_base64: String,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub logical_width: u32,
    pub logical_height: u32,
    /// R13:当前覆盖层缺少原生选区壳能力(操作条/放大镜/取色/微调)时为
    /// true,前端据此展示不可用能力说明与替代方式,不伪造这些功能。
    pub reduced_capabilities: bool,
    /// R24:能力子集;旧前端忽略未知字段不受影响。
    pub capabilities: OverlayCapabilities,
    pub windows: Vec<ListedWindow>,
    /// R7:窗口级元素吸附可用(平台窗口级检测可用或本会话可枚举窗口)。
    /// Web 覆盖层在区域模式下据此提供悬停高亮、滚轮层级切换与点击吸附。
    pub snap_window_level: bool,
    /// R7:控件级元素吸附可用;不可用时按现有能力说明机制给出降级说明。
    pub snap_control_level: bool,
    /// 画面已定:不再框选或点窗,浮层即工作区。
    pub fixed: bool,
    /// 进入工作区时已有的标注(相对当前画面)。
    pub annotations: Vec<Annotation>,
    /// 壳上的取字动作:工作区打开后开始取字,不因此关闭浮层。
    pub pending_ocr: bool,
    /// 壳上的识别二维码动作:工作区打开后开始本地识别,不写剪贴板。
    pub pending_qr: bool,
    /// 录屏且格式要求偶数宽高时,确认前的矩形按这个标记收边。
    pub record_even: bool,
    /// 录屏确认前的边框和控制条让位。缺省表示这次不是录屏选区。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_chrome: Option<RecordChromePreview>,
    /// 原生区域选区仅窗口级时，工作区表面显示一次的说明词条。
    /// 放在覆盖层内部，避免单独 toast 被随后的 setFocus 盖住。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snap_notice_key: Option<String>,
}

/// 与 `plan_recording_chrome` 同一套物理像素参数,Web 覆盖层在拖动时就收成成片矩形。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordChromePreview {
    pub border: i32,
    pub control_height: i32,
    pub control_margin: i32,
    pub even: bool,
    pub capture_protection: bool,
    pub fps: u32,
}

#[derive(Debug, Clone)]
pub struct PreviewPayload {
    pub bytes: Vec<u8>,
}

/// 预览头部的复制状态:0=自动复制被设置关闭,1=已复制,2=自动复制失败。
/// 三个状态分开后,预览首条提示不会把"用户主动关闭"误报为失败(R4)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewCopyState {
    Disabled,
    Copied,
    Failed,
}

impl PreviewCopyState {
    pub fn code(self) -> u32 {
        match self {
            Self::Disabled => 0,
            Self::Copied => 1,
            Self::Failed => 2,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DelayPayload {
    pub delay_ms: u64,
    pub mode: CaptureMode,
}

pub fn product_window_labels() -> [&'static str; 5] {
    [PREVIEW, HUB, SETTINGS, HISTORY, GUIDE]
}

pub fn session_window_labels() -> [&'static str; 3] {
    [OVERLAY, DELAY, ERROR]
}

pub fn hide_window(_host: &impl super::HostArg, label: &str) {
    crate::host::hide_capture_window(label);
}

pub fn show_window(_host: &impl super::HostArg, label: &str) {
    crate::host::show_capture_window(label);
}

pub fn close_window(_host: &impl super::HostArg, label: &str) {
    crate::host::close_capture_window(label);
}

pub fn is_visible(_host: &impl super::HostArg, label: &str) -> bool {
    crate::host::capture_window_visible(label)
}

pub fn any_visible(host: &impl super::HostArg, labels: &[&str]) -> bool {
    labels.iter().any(|label| is_visible(host, label))
}

pub fn overlay_payload(
    mode: CaptureMode,
    frame: &Frame,
    monitor: &MonitorGeom,
    windows: Vec<ListedWindow>,
    reduced_capabilities: bool,
    capabilities: OverlayCapabilities,
) -> Result<OverlayPayload, CaptureError> {
    // R7:Web 覆盖层的窗口级吸附唯一数据源是随载荷下发的窗口列表,能力位
    // 只由列表是否非空决定,不混合平台 provider 声明;否则检测可用但列表
    // 为空时(如 Wayland)会宣称窗口级吸附可用却无窗口可悬停/吸附。
    let snap_window_level = !windows.is_empty();
    let snap = super::snap::platform_capability();
    let snap_control_level = snap.control_level();
    let windows = windows
        .into_iter()
        .map(|mut window| {
            window.x -= monitor.physical_x;
            window.y -= monitor.physical_y;
            window
        })
        .collect();
    // 载荷按帧自身长边等比缩放:不再取显示器尺寸当目标做 resize_rgba,
    // 否则非显示器尺寸定帧(裁剪/窗口/上次区域/长截图)会先被压成显示器比例。
    // 前端按"帧→画布"映射呈现,图像与取字层共用同一几何。
    let (width, height) = fit_display(frame.width, frame.height, OVERLAY_PAYLOAD_MAX_EDGE);
    let resized;
    let overlay = if (width, height) == (frame.width, frame.height) {
        frame
    } else {
        resized = super::buffer::resize_rgba(frame, width, height)?;
        &resized
    };
    Ok(OverlayPayload {
        mode,
        png_base64: STANDARD.encode(super::buffer::encode_jpeg(overlay, 70)?),
        width: frame.width,
        height: frame.height,
        scale: frame.scale,
        logical_width: monitor.logical_width,
        logical_height: monitor.logical_height,
        reduced_capabilities,
        capabilities,
        windows,
        snap_window_level,
        snap_control_level,
        fixed: false,
        annotations: Vec::new(),
        pending_ocr: false,
        pending_qr: false,
        record_even: false,
        record_chrome: None,
        snap_notice_key: None,
    })
}

pub fn preview_payload(
    frame: &Frame,
    png: &[u8],
    copy: PreviewCopyState,
    annotations: &[Annotation],
) -> PreviewPayload {
    // One binary response keeps metadata and pixels bound to the same capture.
    // Header: width/height (u32), scale (f64), copy state (u32), annotations JSON
    // length (u32), little-endian, then the annotation JSON, then the PNG.
    // R21:选区即时标注随帧进入预览编辑器(可继续编辑/撤销);空列表编码为 `[]`。
    let annotations = serde_json::to_vec(annotations).unwrap_or_else(|_| b"[]".to_vec());
    let mut bytes = Vec::with_capacity(24 + annotations.len() + png.len());
    bytes.extend_from_slice(&frame.width.to_le_bytes());
    bytes.extend_from_slice(&frame.height.to_le_bytes());
    bytes.extend_from_slice(&frame.scale.to_le_bytes());
    bytes.extend_from_slice(&copy.code().to_le_bytes());
    bytes.extend_from_slice(&(annotations.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&annotations);
    bytes.extend_from_slice(png);
    PreviewPayload { bytes }
}

pub fn open_overlay(
    _host: &impl super::HostArg,
    monitor: &MonitorGeom,
) -> Result<(), CaptureError> {
    crate::host::open_capture_overlay(monitor)
}

pub fn open_preview(_host: &impl super::HostArg, frame: &Frame) -> Result<(), CaptureError> {
    crate::host::open_preview_window(frame)
}

pub fn open_preview_on(
    _host: &impl super::HostArg,
    frame: &Frame,
    monitor: Option<MonitorGeom>,
) -> Result<(), CaptureError> {
    crate::host::open_preview_window_on(frame, monitor)
}

pub fn open_delay(delay_ms: u64, mode: CaptureMode) -> Result<(), CaptureError> {
    crate::host::open_capture_delay(delay_ms, mode)
}

pub fn open_error(_host: &impl super::HostArg, error: &CaptureError) -> Result<(), CaptureError> {
    crate::host::open_capture_error(error)
}

/// Latest toast text, so a freshly created toast view can catch up even if it
/// missed the live event (same pattern as delay/error views). 词条键按当前
/// 语言重新解析,语言切换后重拉不会残留旧语言。
pub fn toast_message() -> Option<String> {
    LAST_TOAST
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|record| record.source.resolve())
}

/// Transient result feedback: one borderless topmost window, replaced on every
/// call, auto-closed after tone-appropriate duration. Never steals focus.
pub fn show_toast(_host: &impl super::HostArg, message: &str) {
    let tone = crate::ui::toast::classify_tone(message);
    show_toast_record(ToastRecord {
        source: ToastSource::Text(message.to_string()),
        tone,
        action: None,
    });
}

/// 显式语义级别的结果提示（不依赖文本关键词猜测）。
pub fn show_toast_with_tone(_host: &impl super::HostArg, message: &str, tone: ToastTone) {
    show_toast_record(ToastRecord {
        source: ToastSource::Text(message.to_string()),
        tone,
        action: None,
    });
}

/// 发送完整显式 Toast 载荷（包含语气与可选文件定位动作）。
pub fn show_toast_payload(_host: &impl super::HostArg, payload: ToastPayload) {
    show_toast_record(ToastRecord {
        source: ToastSource::Text(payload.message),
        tone: payload.tone,
        action: payload.action,
    });
}

/// 保存文件成功的快捷提示：展示文件名并提供一键「打开目录」定位动作。
pub fn show_saved_toast(_host: &impl super::HostArg, name: &str, path: std::path::PathBuf) {
    show_toast_record(ToastRecord {
        source: ToastSource::Key {
            key: "toast.saved".into(),
            params: vec![("name".to_string(), name.to_string())],
        },
        tone: ToastTone::Success,
        action: Some(ToastAction::RevealFile(path)),
    });
}

/// 词条键形式的结果反馈:语言切换后重拉 toast 时按新语言解析。
pub fn show_toast_key(_host: &impl super::HostArg, key: &str) {
    show_toast_record(ToastRecord {
        source: ToastSource::Key {
            key: key.into(),
            params: Vec::new(),
        },
        tone: tone_for_key(key),
        action: None,
    });
}

/// 带 `{name}` 占位符参数的词条 toast。
pub fn show_toast_key_params(_host: &impl super::HostArg, key: &str, params: &[(&str, &str)]) {
    show_toast_record(ToastRecord {
        source: ToastSource::Key {
            key: key.into(),
            params: params
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
        },
        tone: tone_for_key(key),
        action: None,
    });
}

fn show_toast_record(record: ToastRecord) {
    let payload = record.to_payload();
    if payload.message.is_empty() {
        return;
    }
    *LAST_TOAST
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(record);
    crate::host::show_capture_toast_payload(payload);
}

pub(crate) fn toast_origin(
    area: Option<(f64, f64, f64, f64)>,
    width: f64,
    height: f64,
) -> (f64, f64) {
    match area {
        Some((origin_x, origin_y, area_w, area_h)) => (
            (origin_x + area_w - width - TOAST_MARGIN).max(origin_x + TOAST_MARGIN),
            (origin_y + area_h - height - TOAST_MARGIN).max(origin_y + TOAST_MARGIN),
        ),
        None => (TOAST_MARGIN, TOAST_MARGIN),
    }
}

/// 隐藏失败时也不要盖住桌面:1×1 停在屏外。
pub(crate) fn overlay_park_placement() -> ((f64, f64), (f64, f64)) {
    ((-32000.0, -32000.0), (1.0, 1.0))
}

/// 覆盖层会铺满整块显示器,不能要无边框阴影。其余不透明窗保留阴影。
pub(crate) fn window_uses_shadow(label: &str, transparent: bool) -> bool {
    !transparent && label != OVERLAY
}

pub(crate) fn centered_offset(origin: f64, area: f64, window: f64) -> f64 {
    origin + (area - window).max(0.0) / 2.0
}

pub(crate) fn preview_size(frame: &Frame, work_w: f64, work_h: f64) -> (f64, f64) {
    let max_w = (work_w * 0.9).max(1.0);
    let max_h = (work_h * 0.9).max(1.0);
    let chrome = 108.0;
    let min_w = 480.0_f64.min(max_w);
    let min_h = 280.0_f64.min(max_h);
    let width = frame.width.max(1) as f64;
    let height = frame.height.max(1) as f64;
    let scale = (max_w / width)
        .min(((max_h - chrome).max(1.0)) / height)
        .min(1.0);
    (
        (width * scale).max(min_w).min(max_w),
        (height * scale + chrome).max(min_h).min(max_h),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::buffer::Frame;

    #[test]
    fn overlay_covering_a_monitor_does_not_use_a_window_shadow() {
        assert!(!window_uses_shadow(OVERLAY, false));
        assert!(!window_uses_shadow(OVERLAY, true));
        assert!(window_uses_shadow(PREVIEW, false));
        assert!(!window_uses_shadow(PREVIEW, true));
    }

    /// 头部之后的 JSON 长度与 PNG 起点(测试共用)。
    fn payload_parts(bytes: &[u8]) -> (usize, &[u8], &[u8]) {
        let json_len = u32::from_le_bytes(bytes[20..24].try_into().unwrap()) as usize;
        let json = &bytes[24..24 + json_len];
        let png = &bytes[24 + json_len..];
        (json_len, json, png)
    }

    #[test]
    fn binary_preview_preserves_native_size_scale_and_original_png() {
        let frame = Frame {
            width: 2,
            height: 1,
            rgba: vec![1, 2, 3, 255, 4, 5, 6, 128],
            scale: 1.5,
        };
        let png = crate::capture::buffer::encode_png(&frame).unwrap();
        let payload = preview_payload(&frame, &png, PreviewCopyState::Copied, &[]);
        assert_eq!(
            u32::from_le_bytes(payload.bytes[0..4].try_into().unwrap()),
            2
        );
        assert_eq!(
            u32::from_le_bytes(payload.bytes[4..8].try_into().unwrap()),
            1
        );
        assert_eq!(
            f64::from_le_bytes(payload.bytes[8..16].try_into().unwrap()),
            1.5
        );
        assert_eq!(
            u32::from_le_bytes(payload.bytes[16..20].try_into().unwrap()),
            1
        );
        let (json_len, json, png_bytes) = payload_parts(&payload.bytes);
        assert_eq!(json, b"[]");
        assert!(json_len > 0);
        assert_eq!(png_bytes, png.as_slice());
        assert_eq!(
            crate::capture::buffer::decode_png(png_bytes).unwrap().rgba,
            frame.rgba
        );
    }

    #[test]
    fn preview_header_carries_inline_annotations_as_camel_case_json() {
        use crate::annotate::{Annotation, Point};
        let frame = Frame {
            width: 1,
            height: 1,
            rgba: vec![1, 1, 1, 255],
            scale: 1.0,
        };
        let png = crate::capture::buffer::encode_png(&frame).unwrap();
        let annotations = vec![Annotation::Arrow {
            from: Point { x: 1.0, y: 2.0 },
            to: Point { x: 9.0, y: 8.0 },
            color: "#e11d48".into(),
            stroke_width: None,
            bidirectional: false,
            curve_offset: None,
        }];
        let payload = preview_payload(&frame, &png, PreviewCopyState::Copied, &annotations);
        let (_, json, png_bytes) = payload_parts(&payload.bytes);
        let parsed: Vec<Annotation> = serde_json::from_slice(json).unwrap();
        assert_eq!(parsed, annotations);
        assert!(std::str::from_utf8(json)
            .unwrap()
            .contains("\"type\":\"arrow\""));
        assert_eq!(png_bytes, png.as_slice());
    }

    #[test]
    fn preview_header_distinguishes_disabled_from_failed_auto_copy() {
        let frame = Frame {
            width: 1,
            height: 1,
            rgba: vec![9, 9, 9, 255],
            scale: 1.0,
        };
        let png = crate::capture::buffer::encode_png(&frame).unwrap();
        let code = |state: PreviewCopyState| {
            let payload = preview_payload(&frame, &png, state, &[]);
            u32::from_le_bytes(payload.bytes[16..20].try_into().unwrap())
        };
        assert_eq!(code(PreviewCopyState::Disabled), 0);
        assert_eq!(code(PreviewCopyState::Copied), 1);
        assert_eq!(code(PreviewCopyState::Failed), 2);
        let payload = preview_payload(&frame, &png, PreviewCopyState::Disabled, &[]);
        let (_, _, png_bytes) = payload_parts(&payload.bytes);
        assert_eq!(png_bytes, png.as_slice());
    }

    fn frame(width: u32, height: u32) -> Frame {
        Frame {
            width,
            height,
            rgba: vec![0; 4],
            scale: 2.0,
        }
    }

    #[test]
    fn preview_fits_1080p_work_area() {
        let (width, height) = preview_size(&frame(3840, 2160), 1920.0, 1080.0);
        assert!(width <= 1920.0 * 0.9);
        assert!(height <= 1080.0 * 0.9);
        let ratio = 3840.0 / 2160.0;
        assert!((width / (height - 108.0) - ratio).abs() < 0.01);
    }

    #[test]
    fn preview_fits_1366_work_area() {
        let (width, height) = preview_size(&frame(3840, 2160), 1366.0, 720.0);
        assert!(width <= 1366.0 * 0.9);
        assert!(height <= 720.0 * 0.9);
        let ratio = 3840.0 / 2160.0;
        assert!((width / (height - 108.0) - ratio).abs() < 0.01);
    }

    #[test]
    fn preview_scales_up_to_4k_work_area() {
        let (width, height) = preview_size(&frame(3840, 2160), 3840.0, 2160.0);
        assert!(width <= 3840.0 * 0.9);
        assert!(height <= 2160.0 * 0.9);
        assert!(width > 800.0);
        let ratio = 3840.0 / 2160.0;
        assert!((width / (height - 108.0) - ratio).abs() < 0.01);
    }

    #[test]
    fn preview_enforces_minimum_panel() {
        let (width, height) = preview_size(&frame(100, 100), 1920.0, 1080.0);
        assert_eq!(width, 480.0);
        assert_eq!(height, 280.0);
    }

    #[test]
    fn centered_offset_centers_inside_target_work_area() {
        assert_eq!(centered_offset(100.0, 1920.0, 800.0), 100.0 + 560.0);
        assert_eq!(centered_offset(0.0, 500.0, 480.0), 10.0);
        // 窗口大于工作区时贴齐原点,不产生负偏移
        assert_eq!(centered_offset(50.0, 400.0, 600.0), 50.0);
    }

    #[test]
    fn preview_minimum_yields_to_tiny_work_area() {
        let (width, height) = preview_size(&frame(100, 100), 500.0, 400.0);
        assert!(width <= 500.0 * 0.9);
        assert!(height <= 400.0 * 0.9);
    }

    #[test]
    fn preview_small_frame_keeps_native_size() {
        let (width, height) = preview_size(&frame(640, 400), 1920.0, 1080.0);
        assert_eq!(width, 640.0);
        assert_eq!(height, 400.0 + 108.0);
    }

    #[test]
    fn toast_hugs_work_area_bottom_right() {
        let (x, y) = toast_origin(
            Some((100.0, 50.0, 1920.0, 1080.0)),
            TOAST_WIDTH,
            TOAST_HEIGHT,
        );
        assert_eq!(x, 100.0 + 1920.0 - TOAST_WIDTH - TOAST_MARGIN);
        assert_eq!(y, 50.0 + 1080.0 - TOAST_HEIGHT - TOAST_MARGIN);
    }

    #[test]
    fn toast_never_leaves_work_area_or_goes_negative() {
        let (x, y) = toast_origin(Some((0.0, 0.0, 200.0, 40.0)), TOAST_WIDTH, TOAST_HEIGHT);
        assert_eq!((x, y), (TOAST_MARGIN, TOAST_MARGIN));
        let (x, y) = toast_origin(None, TOAST_WIDTH, TOAST_HEIGHT);
        assert_eq!((x, y), (TOAST_MARGIN, TOAST_MARGIN));
    }

    #[test]
    fn overlay_park_is_off_screen_and_tiny() {
        let (pos, size) = overlay_park_placement();
        assert!(pos.0 <= -10000.0);
        assert!(pos.1 <= -10000.0);
        assert_eq!(size.0, 1.0);
        assert_eq!(size.1, 1.0);
    }

    fn solid_frame(width: u32, height: u32) -> Frame {
        Frame {
            width,
            height,
            rgba: vec![9; (width as usize) * (height as usize) * 4],
            scale: 1.0,
        }
    }

    fn decoded_jpeg(payload: &OverlayPayload) -> (u32, u32) {
        let bytes = STANDARD
            .decode(&payload.png_base64)
            .expect("payload is base64");
        let image = image::load_from_memory(&bytes).expect("payload decodes");
        (image.width(), image.height())
    }

    #[test]
    fn overlay_payload_keeps_a_region_frame_aspect() {
        // 选区裁剪帧 400×200 落在 1920×1080 屏上:载荷保持 400×200,不再被
        // 压成显示器比例;前端按帧的等比显示框呈现,取字层与图像共用该映射。
        let frame = solid_frame(400, 200);
        let monitor = MonitorGeom::from_physical("m", 0, 0, 1920, 1080, 1.0);
        let payload = overlay_payload(
            CaptureMode::Region,
            &frame,
            &monitor,
            Vec::new(),
            false,
            OverlayCapabilities::hosted(),
        )
        .expect("payload builds");
        assert_eq!(decoded_jpeg(&payload), (400, 200));
        assert_eq!((payload.width, payload.height), (400, 200));
        assert_eq!(
            (payload.logical_width, payload.logical_height),
            (1920, 1080)
        );
    }

    #[test]
    fn overlay_payload_fits_a_long_frame_by_its_own_long_edge() {
        // 长截图 320×2000:按帧自身长边等比缩到 205×1280,而不是显示器 1280×720。
        let frame = solid_frame(320, 2000);
        let monitor = MonitorGeom::from_physical("m", 0, 0, 1280, 720, 1.0);
        let payload = overlay_payload(
            CaptureMode::LongCapture,
            &frame,
            &monitor,
            Vec::new(),
            false,
            OverlayCapabilities::hosted(),
        )
        .expect("payload builds");
        let (width, height) = decoded_jpeg(&payload);
        assert_eq!(
            (width, height),
            fit_display(320, 2000, OVERLAY_PAYLOAD_MAX_EDGE)
        );
        assert_eq!((width, height), (205, 1280));
        // 等比:载荷宽高比与帧一致(容一个像素的取整误差)。
        let frame_ratio = 320.0 / 2000.0;
        assert!((width as f64 / height as f64 - frame_ratio).abs() < 0.001);
    }

    #[test]
    fn overlay_payload_caps_a_fullscreen_frame_transport_size() {
        // 整屏帧仍按长边 1280 等比传输(与旧行为一致),不因显示几何修复变糊。
        let frame = solid_frame(2560, 1440);
        let monitor = MonitorGeom::from_physical("m", 0, 0, 2560, 1440, 1.0);
        let payload = overlay_payload(
            CaptureMode::Fullscreen,
            &frame,
            &monitor,
            Vec::new(),
            false,
            OverlayCapabilities::hosted(),
        )
        .expect("payload builds");
        assert_eq!(decoded_jpeg(&payload), (1280, 720));
    }

    #[test]
    fn overlay_payload_serializes_reduced_capability_flag_for_frontend() {
        let frame = Frame {
            width: 4,
            height: 4,
            rgba: vec![9; 64],
            scale: 1.0,
        };
        let monitor = MonitorGeom::from_physical("m", 0, 0, 4, 4, 1.0);
        let capabilities = OverlayCapabilities::hosted();
        // R13:前端按 `reducedCapabilities` 渲染能力说明,字段名必须是 camelCase。
        let reduced = overlay_payload(
            CaptureMode::Region,
            &frame,
            &monitor,
            Vec::new(),
            true,
            capabilities,
        )
        .expect("payload builds");
        assert!(reduced.reduced_capabilities);
        let json = serde_json::to_value(&reduced).expect("payload serializes");
        assert_eq!(json["reducedCapabilities"], serde_json::json!(true));
        // R24:能力子集字段名同样为 camelCase。
        assert_eq!(
            json["capabilities"]["inlineAnnotation"],
            serde_json::json!(true)
        );
        assert_eq!(
            json["capabilities"]["workspaceActions"],
            serde_json::json!(true)
        );
        assert_eq!(json["fixed"], serde_json::json!(false));
        // R7:吸附能力字段为 camelCase;Web 路径的窗口级吸附仅由窗口列表
        // 决定,列表为空时即使平台 provider 声明窗口级可用也为 false;
        // 控件级按平台能力(核心任务为降级态)。
        assert_eq!(json["snapWindowLevel"], serde_json::json!(false));
        // 控件级跟随本机探测:有 UIA 时为 true,会话隔离时为 false。
        let control_level = crate::capture::snap::platform_capability().control_level();
        assert_eq!(json["snapControlLevel"], serde_json::json!(control_level));
        assert!(!reduced.snap_window_level);
        assert_eq!(reduced.snap_control_level, control_level);

        // R7:会话能枚举窗口时,Web 覆盖层的窗口级吸附可用。
        let listed = ListedWindow {
            id: "w1".into(),
            app_name: "Notes".into(),
            title: "Notes".into(),
            pid: 11,
            x: 0,
            y: 0,
            width: 400,
            height: 300,
            monitor_id: "m".into(),
            monitor_label: "Display 1".into(),
            logical_bounds: None,
            visible: true,
            owner_is_self: false,
        };
        let with_windows = overlay_payload(
            CaptureMode::Region,
            &frame,
            &monitor,
            vec![listed],
            true,
            capabilities,
        )
        .expect("payload builds");
        assert!(with_windows.snap_window_level);
        assert_eq!(with_windows.windows[0].x, 0);

        let full = overlay_payload(
            CaptureMode::Window,
            &frame,
            &monitor,
            Vec::new(),
            false,
            capabilities,
        )
        .expect("payload builds");
        assert!(!full.reduced_capabilities);
    }

    #[test]
    fn fixed_workspace_payload_carries_pending_recognition_camel_case() {
        // R2/R4:工作区覆盖层载荷必须携带 fixed/annotations/pendingOcr/
        // pendingQr,前端据此渲染工作区动作并在打开后自动进入取字或二维码识别。
        let frame = Frame {
            width: 4,
            height: 4,
            rgba: vec![9; 64],
            scale: 1.0,
        };
        let monitor = MonitorGeom::from_physical("m", 0, 0, 4, 4, 1.0);
        let mut payload = overlay_payload(
            CaptureMode::Region,
            &frame,
            &monitor,
            Vec::new(),
            false,
            OverlayCapabilities::hosted(),
        )
        .expect("payload builds");
        payload.fixed = true;
        payload.pending_ocr = true;
        payload.pending_qr = true;
        payload.annotations = vec![Annotation::Rect {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
            color: "#e11d48".into(),
            stroke_width: None,
            filled: false,
            dashed: false,
        }];
        let json = serde_json::to_value(&payload).expect("payload serializes");
        assert_eq!(json["fixed"], serde_json::json!(true));
        assert_eq!(json["pendingOcr"], serde_json::json!(true));
        assert_eq!(json["pendingQr"], serde_json::json!(true));
        assert_eq!(json["annotations"][0]["type"], serde_json::json!("rect"));
        assert_eq!(json["annotations"][0]["x"], serde_json::json!(1.0));
        // 缺省不带 WindowOnly 说明；有词条时用 camelCase，旧前端可忽略。
        assert!(json.get("snapNoticeKey").is_none());
        payload.snap_notice_key = Some("error.capture.snap_control_unavailable".into());
        let json = serde_json::to_value(&payload).expect("payload serializes");
        assert_eq!(
            json["snapNoticeKey"],
            serde_json::json!("error.capture.snap_control_unavailable")
        );
    }

    #[test]
    fn hosted_capabilities_enable_every_hosted_action() {
        // R19:旧入口开关移除后,可挂载浮层的全部动作与即时标注固定开启。
        let hosted = OverlayCapabilities::hosted();
        assert!(hosted.inline_annotation);
        assert!(hosted.workspace_actions);
        assert!(hosted.copy);
        assert!(hosted.save);
        assert!(hosted.pin);
        assert!(hosted.ocr);
        assert!(hosted.qr);
        let json = serde_json::to_value(hosted).expect("capabilities serialize");
        assert_eq!(json["inlineAnnotation"], serde_json::json!(true));
        assert_eq!(json["workspaceActions"], serde_json::json!(true));
        assert_eq!(json["copy"], serde_json::json!(true));
        assert_eq!(json["save"], serde_json::json!(true));
        assert_eq!(json["pin"], serde_json::json!(true));
        assert_eq!(json["ocr"], serde_json::json!(true));
        assert_eq!(json["qr"], serde_json::json!(true));
    }

    #[test]
    fn overlay_payload_capability_fields_do_not_break_older_consumers() {
        // R24:"忽略未知字段":旧覆盖层只认识能力字段之前的普通形状,
        // 新增 capabilities 不应导致其反序列化失败。
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct LegacyOverlayFrame {
            mode: CaptureMode,
            png_base64: String,
            width: u32,
            height: u32,
            scale: f64,
            logical_width: u32,
            logical_height: u32,
            reduced_capabilities: bool,
            windows: Vec<serde_json::Value>,
        }
        let frame = Frame {
            width: 4,
            height: 4,
            rgba: vec![9; 64],
            scale: 1.0,
        };
        let monitor = MonitorGeom::from_physical("m", 0, 0, 4, 4, 1.0);
        let payload = overlay_payload(
            CaptureMode::Region,
            &frame,
            &monitor,
            Vec::new(),
            true,
            OverlayCapabilities::unhosted(),
        )
        .expect("payload builds");
        let json = serde_json::to_value(&payload).expect("payload serializes");
        let legacy: LegacyOverlayFrame =
            serde_json::from_value(json).expect("older consumer ignores unknown fields");
        assert_eq!(legacy.mode, CaptureMode::Region);
        assert!(!legacy.png_base64.is_empty());
        assert_eq!(legacy.width, 4);
        assert_eq!(legacy.height, 4);
        assert_eq!(legacy.scale, 1.0);
        assert_eq!(legacy.logical_width, 4);
        assert_eq!(legacy.logical_height, 4);
        assert!(legacy.reduced_capabilities);
        assert!(legacy.windows.is_empty());
    }

    #[test]
    fn tone_for_key_maps_known_toast_keys_explicitly() {
        assert_eq!(tone_for_key("toast.saved"), ToastTone::Success);
        assert_eq!(tone_for_key("toast.copied"), ToastTone::Success);
        assert_eq!(tone_for_key("toast.copy_failed"), ToastTone::Danger);
        assert_eq!(tone_for_key("error.capture.export"), ToastTone::Danger);
        assert_eq!(tone_for_key("toast.recording_busy"), ToastTone::Warning);
        assert_eq!(tone_for_key("clipboard.hint.truncated"), ToastTone::Warning);
        assert_eq!(tone_for_key("toast.reveal_failed"), ToastTone::Warning);
        assert_eq!(tone_for_key("toast.ocr_progress"), ToastTone::Info);
    }
}
