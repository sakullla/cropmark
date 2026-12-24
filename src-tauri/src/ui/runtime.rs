//! 原生应用主线程事件循环。
//!
//! 一个 `winit` 事件循环驱动多个普通窗口；每个窗口拥有独立的 egui 上下文与
//! wgpu surface，但共享同一个 adapter/device/queue。关闭/唤出由
//! [`WindowManager`] 决定，后台线程通过 [`MainThreadDispatch`] 投递命令。

mod offscreen;
pub use offscreen::render_ui;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::ViewportId;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId, WindowLevel};

use crate::events::AppEvent;
use crate::hotkeys::{self, HotkeyTarget};
use crate::i18n;
use crate::system::menu::{self, MenuCommand, MenuMonitor, MenuState};
use crate::tray;

use super::dispatch::{MainThreadDispatch, NativeEvent, NativeUi, UiCommand, UiDispatcher};
use super::history::{HistoryCommand, HistoryView};
use super::hub::{HubTab, HubView};
use super::manager::{CloseAction, OpenAction, WindowManager, WindowStatus};
use super::pin::PinCommand;
use super::preview::{PreviewCommand, PreviewInput, PreviewView, TransformDirection};
use super::settings::{SettingsCommand, SettingsView};
use super::theme::{Theme, ThemeMode};
use super::toast::{work_area, TOAST_MARGIN};
use super::views::{self, ViewRequest, WindowView};
use super::window::WindowKey;

use crate::annotate::FrameTransform;
use crate::capture::session::{
    self, PreviewSnapshot, PreviewTransformOutcome, RotationDirection,
};
use crate::platform::window_effects;

pub const USAGE: &str = "\
cropmark — Cropmark 截图工具

用法:
  cropmark [--window <label>]... [--demo] [--no-windows] [--exit-when-empty]
  cropmark --render-ui <hub|hub-history|hub-settings|hub-guide|settings|guide|history|preview|preview-beautify|record-control|record-preview|region|region-pick|region-drag|region-style|region-menu|window-hover|window-locked|window-picker|pin|pin-hover|pin-menu|ocr|qr|scroll|capture-delay|capture-error|toast> <文件.png>
           [--theme light|dark] [--accent cobalt|iris|amber|jade|graphite] [--language zh-CN|en] [--scale 1.5] [--size 960x640]
           [--section capture|shortcuts|recording|history|export|general|about]

选项:
  --window <label>      仅打开指定窗口，可重复：hub、settings、preview、history、guide、
                        scroll、record-control、record-overlay、toast、
                        capture-delay、capture-error、pin-<n>
  --demo                打开主中心（含设置、历史与使用帮助三页签）
  --no-windows          启动后不创建窗口（托盘常驻语义）
  --exit-when-empty     最后一个窗口关闭后退出，便于自动化/手工验收
  -h, --help            显示本帮助
";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeOptions {
    /// None 遵循平台启动规则，Some 仅打开指定窗口（空列表即 --no-windows）。
    pub initial_windows: Option<Vec<WindowKey>>,
    /// 最后一个窗口销毁后退出；正式常驻应用保持 false。
    pub exit_when_empty: bool,
}

impl NativeOptions {
    pub fn from_args<I: IntoIterator<Item = String>>(args: I) -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = args.into_iter();
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--demo" => {
                    options.initial_windows = Some(vec![
                        WindowKey::Settings,
                        WindowKey::History,
                        WindowKey::Guide,
                    ]);
                }
                "--no-windows" => options.initial_windows = Some(Vec::new()),
                "--exit-when-empty" => options.exit_when_empty = true,
                "--window" | "-w" => {
                    let label = args
                        .next()
                        .ok_or_else(|| "`--window` 需要一个 label".to_owned())?;
                    let key = WindowKey::from_label(&label).ok_or_else(|| {
                        format!("未知窗口 label `{label}`；可用值见 `cropmark --help`")
                    })?;
                    let windows = options.initial_windows.get_or_insert_with(Vec::new);
                    if !windows.contains(&key) {
                        windows.push(key);
                    }
                }
                other => return Err(format!("未知参数 `{other}`；使用 `--help` 查看用法")),
            }
        }
        Ok(options)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeError(pub String);

impl fmt::Display for NativeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for NativeError {}

/// 窗口释放方式。抓取隐藏与用户真实关闭必须走不同路径：隐藏保留窗口与
/// 视图状态，只有关闭才按 `WindowSpec` 销毁。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowDisposal {
    Hide,
    Destroy,
}

#[derive(Debug, Clone, Copy)]
struct ResolvedPinTarget {
    cursor: Option<(f64, f64)>,
    work: Option<(f64, f64, f64, f64)>,
    scale: f64,
    physical_scale: Option<f64>,
}

/// 新建窗口的首次几何（逻辑像素）：位置 + 尺寸。贴图窗口按内容尺寸创建，
/// 不走默认居中。Windows/X11 下携带 `physical_scale` 以按目标屏物理像素精确创建，
/// 彻底消除异构 DPI 坐标扭曲。
#[derive(Debug, Clone, Copy, PartialEq)]
struct PinPlacement {
    position: (f64, f64),
    size: (f64, f64),
    physical_scale: Option<f64>,
}

/// 预览几何变换的种类（来自视图命令）。
#[derive(Debug, Clone, Copy)]
enum PreviewTransformKind {
    RotateLeft,
    RotateRight,
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    Undo,
    Redo,
}

/// 全部窗口关闭后释放共享 wgpu 设备、系统大字体与闲置图标蒙版的宽限时长。
const GPU_RELEASE_GRACE: Duration = Duration::from_secs(5);
/// 离线 OCR 引擎空闲超时：超过后自动卸载 3 个 ONNX/DirectML 会话，下次取字透明重载。
const OCR_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

struct PreviewSaveOutcome {
    name: String,
    path: std::path::PathBuf,
    format: crate::settings::ExportFormat,
    quality: crate::settings::ExportQuality,
    last_dir: Option<String>,
}

/// 将托盘录制状态镜像与 `MenuState` 同步到核心会话状态；仅当任一侧不一致时更新并返回 `true`。
fn reconcile_tray_recording_state(
    record_active: &mut bool,
    state: &mut MenuState,
    active: bool,
) -> bool {
    if *record_active == active && state.recording_active == active {
        return false;
    }
    *record_active = active;
    state.recording_active = active;
    true
}

/// 取消尚未开始采集的录屏会话（Ready / Countdown），释放会话槽位、HUD 上下文与暂存预览。
fn cancel_pre_capture_recording_session() {
    if let Some(recording) =
        crate::capture::session::take_recording_session(&crate::capture::CaptureHost)
    {
        recording.cancel();
    }
    crate::ui::record::clear_hud_context();
    if let Some(output) = crate::ui::record::take_parked_preview() {
        crate::record::discard_recording(&output);
    }
}

type SettingsSaveResultSlot = Arc<Mutex<Option<(u64, Result<(), String>)>>>;

/// 预览后台任务结果：变换/识别/光栅化导出在主线程之外计算，完成后定向唤醒
/// `WindowKey::Preview`，避免重绘全部无关窗口。
enum PreviewJob {
    Transform {
        result: Result<PreviewTransformOutcome, String>,
        direction: TransformDirection,
        note_key: &'static str,
    },
    OcrStage {
        job_id: u64,
        stage: crate::ocr::OcrStage,
    },
    Ocr {
        job_id: u64,
        result: Result<crate::ocr::OcrDocument, crate::ocr::OcrError>,
    },
    Qr(Result<crate::qr::QrPayload, String>),
    Copy {
        result: Result<(), String>,
        annotated: bool,
        close_after: bool,
    },
    CopyFile(Result<(), String>),
    QuickSave(Result<crate::export::QuickSaveOutcome, String>),
    Save(Result<Option<PreviewSaveOutcome>, String>),
    Pin {
        result: Result<crate::pin::NativePin, String>,
        physical_scale: Option<f64>,
    },
    UpdatePin {
        label: String,
        result: Result<(), String>,
    },
    PickBeautifyImage(Option<String>),
}

/// 附带预览会话代际的后台任务回执：防止旧任务（例如保存对话框打开期间切换了新截图）
/// 误清除新会话 `busy` 锁或把状态写回错误会话。
struct PreviewJobEntry {
    generation: u64,
    job: PreviewJob,
}

fn preview_job_matches_view(
    has_renderer: bool,
    view_generation: Option<u64>,
    job_generation: u64,
) -> bool {
    has_renderer && view_generation == Some(job_generation)
}

struct PinSaveOutcome {
    name: String,
    path: std::path::PathBuf,
    format: crate::settings::ExportFormat,
    last_dir: Option<String>,
}

/// 贴图后台异步任务结果（复制/保存编码与磁盘/剪贴板 IO 不阻塞 UI 线程）。
enum PinJob {
    Copy {
        label: String,
        result: Result<String, String>,
    },
    Save {
        label: String,
        result: Result<Option<PinSaveOutcome>, String>,
    },
    DroppedFile {
        result: Result<(crate::pin::NativePin, bool), String>,
        physical_scale: Option<f64>,
    },
}

/// 录屏异步保存后台任务结果（文件对话框 + 原子移动不在 UI 线程阻塞）。
enum RecordJob {
    Saved {
        name: String,
        path: std::path::PathBuf,
        last_dir: Option<String>,
        /// 预览裁剪导出成功后保留原始临时录像供二次裁剪。
        kept_preview: Option<crate::record::RecordingOutput>,
    },
    Cancelled {
        output: crate::record::RecordingOutput,
        retry: bool,
    },
    Failed {
        output: crate::record::RecordingOutput,
        message: String,
        retry: bool,
    },
}

/// 历史画廊后台任务结果：全图解码、复制、保存、贴图、再编辑与磁盘变更均不在 UI 线程阻塞。
enum HistoryJob {
    StatusKey(&'static str),
    Saved {
        text: String,
        format: crate::settings::ExportFormat,
        quality: crate::settings::ExportQuality,
        last_dir: Option<String>,
    },
    Error(String),
    Payload {
        seq: u64,
        payload: Box<crate::history::HistoryListPayload>,
        status_key: Option<&'static str>,
    },
    OpenPin {
        result: Result<crate::pin::NativePin, String>,
        physical_scale: Option<f64>,
    },
    OpenPreview(Result<(), String>),
    /// 批量导出/清理孤立文件/重建或清空索引后的完成反馈与磁盘统计更新。
    Toast {
        message: String,
        tone: super::toast::ToastTone,
        action: Option<super::toast::ToastAction>,
        reload: bool,
    },
    /// 手动重建历史 OCR 索引的落盘重置已完成，可安全按代际调度后台步进。
    OcrRebuildPrepared {
        generation: u64,
        result: Result<usize, String>,
    },
}

/// 静默直接区域 OCR 后台识别结果（R6）。
struct SilentOcrJob {
    frame: crate::capture::buffer::Frame,
    result: Result<crate::ocr::OcrDocument, crate::ocr::OcrError>,
}

/// 历史库空闲低优先级后台 OCR 索引单步结果（R6，附带单调代际号防止旧线程回包污染新重建）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HistoryOcrStep {
    generation: u64,
    kind: HistoryOcrStepKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryOcrStepKind {
    IndexedOne,
    IdleComplete,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryOcrStepAction {
    Stale { reschedule_rebuild: bool },
    IndexedOne,
    IdleComplete { manual_rebuild_completed: bool },
    Stopped,
}

/// 历史后台 OCR 索引调度状态机：用单调代际隔离旧取消线程与异步落盘重置。
#[derive(Default)]
struct HistoryOcrIndexerState {
    generation: u64,
    running_generation: Option<u64>,
    cancel: Option<Arc<AtomicBool>>,
    manual_rebuild: bool,
    rebuild_resetting: bool,
    next_at: Option<Instant>,
}

impl HistoryOcrIndexerState {
    fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.next_at = None;
        self.manual_rebuild = false;
        self.rebuild_resetting = false;
        if let Some(flag) = self.cancel.take() {
            flag.store(true, Ordering::Release);
        }
    }

    fn begin_manual_rebuild(&mut self) -> u64 {
        self.cancel();
        self.manual_rebuild = true;
        self.rebuild_resetting = true;
        self.generation
    }

    fn on_rebuild_prepared(
        &mut self,
        generation: u64,
        ok: bool,
        now: Instant,
        delay: Duration,
    ) -> bool {
        if generation != self.generation || !self.rebuild_resetting {
            return false;
        }
        self.rebuild_resetting = false;
        if !ok {
            self.manual_rebuild = false;
            return false;
        }
        self.schedule(true, now, delay);
        true
    }

    fn schedule(&mut self, enabled: bool, now: Instant, delay: Duration) {
        if !(enabled || self.manual_rebuild) {
            return;
        }
        if self.rebuild_resetting || self.running_generation.is_some() {
            return;
        }
        let target = now + delay;
        self.next_at = Some(match self.next_at {
            Some(existing) if existing <= target => existing,
            _ => target,
        });
    }

    fn try_start(
        &mut self,
        enabled: bool,
        now: Instant,
        busy: bool,
    ) -> Option<(u64, Arc<AtomicBool>)> {
        let due = self.next_at?;
        if now < due {
            return None;
        }
        self.next_at = None;
        if !(enabled || self.manual_rebuild)
            || self.rebuild_resetting
            || self.running_generation.is_some()
            || busy
        {
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(Arc::clone(&cancel));
        self.running_generation = Some(self.generation);
        Some((self.generation, cancel))
    }

    fn on_spawn_failed(&mut self, generation: u64) {
        if self.running_generation == Some(generation) {
            self.running_generation = None;
            self.cancel = None;
        }
    }

    fn on_step(
        &mut self,
        step: HistoryOcrStep,
        enabled: bool,
        now: Instant,
    ) -> HistoryOcrStepAction {
        if self.running_generation == Some(step.generation) {
            self.running_generation = None;
            if step.generation == self.generation {
                self.cancel = None;
            }
        }
        if step.generation != self.generation {
            let reschedule =
                self.running_generation.is_none() && self.manual_rebuild && !self.rebuild_resetting;
            if reschedule {
                self.schedule(enabled, now, Duration::from_millis(200));
            }
            return HistoryOcrStepAction::Stale {
                reschedule_rebuild: reschedule,
            };
        }
        match step.kind {
            HistoryOcrStepKind::IndexedOne => {
                self.schedule(enabled, now, Duration::from_millis(350));
                HistoryOcrStepAction::IndexedOne
            }
            HistoryOcrStepKind::IdleComplete => {
                let manual_rebuild_completed = std::mem::take(&mut self.manual_rebuild);
                HistoryOcrStepAction::IdleComplete {
                    manual_rebuild_completed,
                }
            }
            HistoryOcrStepKind::Stopped => {
                self.manual_rebuild = false;
                HistoryOcrStepAction::Stopped
            }
        }
    }
}

/// 配置导出/导入后台文件对话框结果（R8）。
enum SettingsTransferResult {
    Exported(std::path::PathBuf),
    Imported(Box<crate::settings::StoredSettings>),
    Error(String),
}

fn format_recent_capture_label(entry: &crate::history::HistoryEntry) -> String {
    let dims = format!("{}×{}", entry.width, entry.height);
    let note = entry.note.trim();
    if !note.is_empty() {
        let preview: String = note.chars().take(24).collect();
        let suffix = if note.chars().count() > 24 { "…" } else { "" };
        return format!("{preview}{suffix} ({dims})");
    }
    if let Some(mode) = entry.mode.as_deref() {
        let key = match mode {
            "region" => Some("history.mode.region"),
            "window" => Some("history.mode.window"),
            "fullscreen" => Some("history.mode.fullscreen"),
            "long" => Some("history.mode.long"),
            _ => None,
        };
        if let Some(key) = key {
            return format!("{} · {dims}", i18n::t(key));
        }
    }
    dims
}

fn format_ocr_excerpt(text: &str, max_chars: usize) -> String {
    let collapsed: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let count = collapsed.chars().count();
    if count <= max_chars {
        collapsed
    } else {
        let head: String = collapsed.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

/// 历史写操作串行队列项：按提交顺序 FIFO 执行并生成单调递增快照序号，
/// 避免连续快速标星/备注/删除/撤销产生乱序快照覆盖 UI。
enum HistoryWriteAction {
    SetFavorite { id: String, favorite: bool },
    SetFavoriteBatch { ids: Vec<String>, favorite: bool },
    SetNote { id: String, note: String },
    Delete { id: String },
    DeleteBatch { ids: Vec<String> },
    Clear,
    Undo,
}

struct HistoryWriteTask {
    dir: std::path::PathBuf,
    action: HistoryWriteAction,
}

#[derive(Default)]
struct HistoryWriteQueue {
    pending: VecDeque<HistoryWriteTask>,
    running: bool,
    next_seq: u64,
}

fn should_apply_history_payload(last_seq: u64, incoming_seq: u64) -> bool {
    incoming_seq > last_seq
}

fn drain_history_write_queue(
    writes: &Mutex<HistoryWriteQueue>,
    mut emit: impl FnMut(HistoryJob),
) {
    struct PanicGuard<'a> {
        queue: &'a Mutex<HistoryWriteQueue>,
        armed: bool,
    }
    impl Drop for PanicGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                if let Ok(mut guard) = self.queue.lock() {
                    guard.running = false;
                }
            }
        }
    }
    let mut panic_guard = PanicGuard {
        queue: writes,
        armed: true,
    };
    loop {
        let task = {
            let mut guard = writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(task) = guard.pending.pop_front() else {
                guard.running = false;
                panic_guard.armed = false;
                return;
            };
            task
        };
        let (dir, action) = (task.dir, task.action);
        let outcome = match action {
            HistoryWriteAction::SetFavorite { id, favorite } => {
                let status_key = if favorite {
                    "history.favorited"
                } else {
                    "history.unfavorited"
                };
                crate::history::set_favorite(&dir, &id, favorite).map(|()| Some(status_key))
            }
            HistoryWriteAction::SetFavoriteBatch { ids, favorite } => {
                let status_key = if favorite {
                    "history.favorited"
                } else {
                    "history.unfavorited"
                };
                crate::history::set_favorites(&dir, &ids, favorite).map(|_| Some(status_key))
            }
            HistoryWriteAction::SetNote { id, note } => {
                crate::history::set_note(&dir, &id, &note).map(|()| Some("history.note_saved"))
            }
            HistoryWriteAction::Delete { id } => {
                crate::history::delete_entry(&dir, &id).map(|()| None)
            }
            HistoryWriteAction::DeleteBatch { ids } => {
                crate::history::delete_entries(&dir, &ids).map(|_| None)
            }
            HistoryWriteAction::Clear => crate::history::clear_entries(&dir).map(|()| None),
            HistoryWriteAction::Undo => crate::history::undo_pending_delete(&dir).map(|_| None),
        };
        let job = match outcome {
            Ok(status_key) => {
                let payload = crate::history::list_payload(&dir);
                let seq = {
                    let mut guard = writes
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.next_seq = guard.next_seq.wrapping_add(1);
                    guard.next_seq
                };
                HistoryJob::Payload {
                    seq,
                    payload: Box::new(payload),
                    status_key,
                }
            }
            Err(error) => HistoryJob::Error(error),
        };
        emit(job);
    }
}

/// 窗口标题栏明暗主题同步：显式亮/暗强制同步 Windows DWM / macOS 原生外观，
/// 跟随系统传 `None` 交由操作系统托管。
fn window_theme_override(mode: ThemeMode) -> Option<winit::window::Theme> {
    match mode {
        ThemeMode::Light => Some(winit::window::Theme::Light),
        ThemeMode::Dark => Some(winit::window::Theme::Dark),
        ThemeMode::System => None,
    }
}

/// 计算事件循环的下一次唤醒截止点；所有定时条件均为空时返回 `None`，进入纯 `ControlFlow::Wait`。
fn next_wait_deadline(
    repaint: Option<Instant>,
    gpu_release: Option<Instant>,
    ocr_idle: Option<Instant>,
) -> Option<Instant> {
    [repaint, gpu_release, ocr_idle]
        .into_iter()
        .flatten()
        .min()
}

fn wake_event_loop(proxy: &EventLoopProxy<NativeEvent>) {
    let _ = proxy.send_event(NativeEvent::Command(UiCommand::Task(Box::new(|| {}))));
}

/// 筛选当前可见（`WindowStatus::Created`）的贴图窗口，与用户已主动隐藏的贴图隔离。
fn collect_visible_pins_for_capture_hide(
    keys: impl IntoIterator<Item = WindowKey>,
    manager: &WindowManager,
) -> Vec<WindowKey> {
    keys.into_iter()
        .filter(|key| {
            matches!(key, WindowKey::Pin(_)) && manager.status(*key) == Some(WindowStatus::Created)
        })
        .collect()
}

/// 取出本次截屏隐藏且仍存活的贴图集合，并清空追踪集；
/// 若截屏期间用户主动切换为「隐藏全部贴图」（`pins_user_hidden == true`），
/// 仅清空追踪集而不恢复可见，保持与托盘隐藏态同步。
fn take_capture_hidden_pins_to_restore(
    capture_hidden: &mut HashSet<WindowKey>,
    pins_user_hidden: bool,
    is_live: impl Fn(WindowKey) -> bool,
) -> Vec<WindowKey> {
    let mut restored: Vec<WindowKey> = capture_hidden
        .drain()
        .filter(|&key| !pins_user_hidden && is_live(key))
        .collect();
    restored.sort();
    restored
}

/// Windows 建窗时可能先排入系统默认尺寸。只接受仍匹配客户区的非零物理尺寸，
/// 避免把旧事件当成拖拽，再把错误的等比缩放结果写回窗口。
fn pin_resize_is_current(reported: PhysicalSize<u32>, current: PhysicalSize<u32>) -> bool {
    reported.width != 0 && reported.height != 0 && reported == current
}

/// 菜单首次显示和调整高度时可能先失焦又立即获焦，处理失焦通知时以当前焦点为准。
fn close_pin_menu_on_blur(was_focused: bool, has_focus: bool) -> bool {
    was_focused && !has_focus
}

/// 判断贴图窗口当前逻辑尺寸是否偏离核心权威几何（任一轴超过 1.5px 需回正 OS 窗口尺寸）。
fn pin_size_needs_correction(expected: (f64, f64), actual: (f64, f64)) -> bool {
    (expected.0 - actual.0).abs() > 1.5 || (expected.1 - actual.1).abs() > 1.5
}

/// 判定当前是否所有非截屏隐藏的存活贴图都已被用户隐藏（含一键隐藏、按组隐藏与逐条隐藏）。
fn effective_pins_hidden(
    pins_user_hidden: bool,
    keys: impl IntoIterator<Item = WindowKey>,
    hidden_pins: &BTreeSet<WindowKey>,
    capture_hidden: &HashSet<WindowKey>,
) -> bool {
    if pins_user_hidden {
        return true;
    }
    let mut saw_non_capture_pin = false;
    for key in keys {
        if !matches!(key, WindowKey::Pin(_)) || capture_hidden.contains(&key) {
            continue;
        }
        saw_non_capture_pin = true;
        if !hidden_pins.contains(&key) {
            return false;
        }
    }
    saw_non_capture_pin
}

/// 规划用户主动「隐藏/显示全部贴图」动作，与截屏前自动隐藏集 `capture_hidden` 严格隔离：
/// - 隐藏时返回全部存活贴图键并置 `next_hidden = true`；
/// - 显示时仅恢复未处于 `capture_hidden` 中的贴图键并置 `next_hidden = false`。
fn plan_toggle_all_pins(
    currently_hidden: bool,
    keys: impl IntoIterator<Item = WindowKey>,
    capture_hidden: &HashSet<WindowKey>,
) -> (bool, Vec<WindowKey>) {
    let next_hidden = !currently_hidden;
    let mut targets: Vec<WindowKey> = keys
        .into_iter()
        .filter(|key| {
            matches!(key, WindowKey::Pin(_))
                && (next_hidden || !capture_hidden.contains(key))
        })
        .collect();
    targets.sort();
    (next_hidden, targets)
}

/// 将独立小贴图右键菜单浮层位置钳制在显示器工作区内，避免屏幕边缘裁切。
fn clamp_menu_origin(
    anchor: (f64, f64),
    menu_size: (f64, f64),
    work: (f64, f64, f64, f64),
) -> (f64, f64) {
    let (wx, wy, ww, wh) = work;
    let max_x = wx + (ww - menu_size.0).max(0.0);
    let max_y = wy + (wh - menu_size.1).max(0.0);
    (anchor.0.clamp(wx, max_x), anchor.1.clamp(wy, max_y))
}

/// 抓取前后隐藏窗口：普通产品窗隐藏复用，不因窗口规格的 `Destroy` 而销毁；
/// QuickAccess 截后快捷浮窗在取消截屏时不会恢复，直接销毁释放渲染器、缓存帧并允许触发 5 秒闲置清理。
fn disposal_for_capture_hide(key: WindowKey) -> WindowDisposal {
    if key == WindowKey::QuickAccess {
        WindowDisposal::Destroy
    } else {
        WindowDisposal::Hide
    }
}

/// 首次引导只在用户真实关闭帮助窗时算完成；抓取隐藏/取消不写状态。
fn disposal_finishes_onboarding(disposal: WindowDisposal, key: WindowKey) -> bool {
    disposal == WindowDisposal::Destroy && key == WindowKey::Guide
}

/// 启动阶段要打开的窗口与托盘降级反馈。
///
/// 托盘不可用（典型为 Linux 没有 StatusNotifierWatcher）时即使传了
/// `--no-windows` 也不能静默常驻：进程既没有托盘也没有窗口，用户既看不到
/// 状态也没有退出入口。此时必须像 legacy setup 一样打开设置（无托盘提示
/// 与退出入口）并显示一次 toast。`--no-windows` 只在托盘可用时压掉窗口。
#[derive(Debug, Clone, PartialEq, Eq)]
struct StartupPlan {
    /// 依次打开/唤出的窗口；托盘不可用时设置排在最前。
    windows: Vec<WindowKey>,
    /// 是否显示托盘不可用的可见通知（不只是一条日志）。
    tray_feedback: bool,
}

fn startup_plan(
    tray_available: bool,
    initial_windows: Option<&[WindowKey]>,
    onboarding_pending: bool,
    open_settings_on_launch: bool,
) -> StartupPlan {
    let mut windows = Vec::new();
    if !tray_available {
        windows.push(WindowKey::Settings);
    }
    if let Some(requested) = initial_windows {
        for key in requested {
            if !windows.contains(key) {
                windows.push(*key);
            }
        }
    } else if tray_available {
        if onboarding_pending {
            windows.push(WindowKey::Guide);
        } else if open_settings_on_launch {
            windows.push(WindowKey::Settings);
        }
    }
    StartupPlan {
        windows,
        tray_feedback: !tray_available,
    }
}

impl From<winit::error::EventLoopError> for NativeError {
    fn from(error: winit::error::EventLoopError) -> Self {
        Self(format!("winit event loop: {error}"))
    }
}

/// 原生入口：加载设置、安装 AppCtx/UiHost 并运行主线程事件循环。
pub fn run(options: NativeOptions) -> Result<(), NativeError> {
    // R15/R18:从进程入口附近开始计时，就绪日志用同一 Instant 计量。
    let startup_started = Instant::now();
    crate::capture::platform::enable_per_monitor_v2();
    let event_loop = EventLoop::<NativeEvent>::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let dispatcher = Arc::new(MainThreadDispatch::new(proxy.clone()));
    // R1:单实例闸门先于任何窗口/热键创建。已有实例时转发后直接退出。
    let launch_dispatch = dispatcher.clone();
    let handler = crate::single_instance::settings_handler(move || {
        let _ = launch_dispatch.dispatch(UiCommand::Open(WindowKey::Settings));
    });
    let _primary =
        match crate::single_instance::acquire(crate::single_instance::INSTANCE_ID, handler) {
            Ok(crate::single_instance::Acquire::Primary(primary)) => Some(primary),
            Ok(crate::single_instance::Acquire::Forwarded) => return Ok(()),
            Err(error) => {
                eprintln!("Cropmark: single instance unavailable: {error}");
                None
            }
        };

    let paths = crate::paths::AppPaths::platform();
    // settings-guide 发现：native 入口必须自己安装日志/崩溃记录，不能依赖
    // 已删除的旧壳。日志目录与 0.3.48 相同，升级后能继续找到旧记录。
    crate::logging::install_native(&paths.log_dir);
    let stored = crate::settings::load_from_path(&paths.settings_file()).sanitized();
    crate::i18n::set_language(crate::i18n::resolve_setting(&stored.language));

    let context = crate::context::install(paths, stored.clone());
    let _ = crate::context::set_ui(Box::new(NativeUi::new(dispatcher.clone())));

    // 托盘/Dock 动作统一回到主线程；菜单事件来源不同，命令模型相同。
    let menu_proxy = proxy.clone();
    menu::install_handler(Arc::new(move |command| {
        let _ = menu_proxy.send_event(NativeEvent::Menu(command));
    }));

    // 后台事件总线 → winit 用户事件。线程在事件循环退出后因发送失败自然结束。
    let events = context.events.subscribe();
    let event_proxy = proxy.clone();
    std::thread::Builder::new()
        .name("cropmark-ui-events".into())
        .spawn(move || {
            while let Ok(event) = events.recv() {
                if event_proxy
                    .send_event(NativeEvent::Command(UiCommand::Event(event)))
                    .is_err()
                {
                    break;
                }
            }
        })
        .map_err(|error| NativeError(format!("启动 UI 事件转发线程失败: {error}")))?;

    let mut application = NativeApp::new(proxy, stored, options, startup_started);
    event_loop.run_app(&mut application)?;
    // 守卫在这里才析构：进程存活期间始终持有单实例锁。
    let _ = _primary;
    Ok(())
}

type HistorySummarySlot = Arc<
    Mutex<
        Option<(
            Vec<crate::system::menu::RecentCaptureItem>,
            crate::history::HistoryDiskStats,
        )>,
    >,
>;

struct NativeApp {
    proxy: EventLoopProxy<NativeEvent>,
    manager: WindowManager,
    hotkeys: hotkeys::NativeHotkeys,
    /// 延时倒计时活跃期间经共享 `NativeHotkeys` 注册的临时 Escape 热键，退出/取消后立即注销。
    delay_escape: Option<global_hotkey::hotkey::HotKey>,
    /// 录屏 3-2-1 倒计时期间经共享 `NativeHotkeys` 注册的临时 Escape 热键，离开倒计时立即注销。
    record_escape: Option<global_hotkey::hotkey::HotKey>,
    renderers: BTreeMap<WindowKey, WindowRenderer>,
    views: BTreeMap<WindowKey, WindowView>,
    window_keys: HashMap<WindowId, WindowKey>,
    repaint_deadlines: BTreeMap<WindowKey, Instant>,
    /// 新建贴图窗口的首次位置/尺寸：窗口以 `visible(false)` 创建，显示前就
    /// 落到目标位置，避免先居中再跳到光标处的闪烁。
    pin_placements: HashMap<WindowKey, PinPlacement>,
    /// R2: 本次截屏前由 `PinCaptureHide(true)` 隐藏的贴图集合，与用户主动隐藏隔离；
    /// 截屏结束/取消收到 `PinCaptureHide(false)` 后仅恢复本集合内仍存活的贴图。
    capture_hidden_pins: HashSet<WindowKey>,
    /// R4: 用户主动「隐藏全部贴图」状态，与截屏前自动隐藏严格隔离。
    pins_user_hidden: bool,
    /// R5: 被用户单独隐藏或按组隐藏的贴图集合（供主中心贴图管理与组显隐联动追踪）。
    hidden_pins: BTreeSet<WindowKey>,
    /// R4: 当前独立小贴图右键菜单关联的目标贴图 label 与焦点状态。
    pin_menu_target: Option<String>,
    pin_menu_focused: bool,
    /// R4: 贴图异步保存后台任务结果队列。
    pin_jobs: Arc<Mutex<Vec<PinJob>>>,
    /// 预览后台任务结果队列（每项附带会话 generation 校验，避免跨会话覆写）。
    preview_jobs: Arc<Mutex<Vec<PreviewJobEntry>>>,
    /// OCR 后台识别代际与取消标志：取消或重启识别后忽略过期阶段与结果。
    ocr_job_id: u64,
    ocr_cancel: Option<Arc<AtomicBool>>,
    /// R6: 直接区域 OCR 静默复制模式标记、在途取消与最近一次结果缓存（供 Toast 点击进入检视器）。
    pending_silent_direct_ocr: bool,
    silent_ocr_cancel: Option<Arc<AtomicBool>>,
    silent_ocr_jobs: Arc<Mutex<Vec<SilentOcrJob>>>,
    last_silent_ocr: Option<(crate::capture::buffer::Frame, crate::ocr::OcrDocument)>,
    /// R6: 历史库空闲低优先级后台 OCR 索引器状态（遇截屏/录屏/前台 OCR 立即让路取消）。
    history_ocr_indexer: HistoryOcrIndexerState,
    history_ocr_steps: Arc<Mutex<Vec<HistoryOcrStep>>>,
    /// R9: 历史待撤销删除的统一到期时刻（替代 8 秒睡眠线程）。
    history_pending_deadline: Option<Instant>,
    /// R8: 托盘「最近截图」摘要缓存与异步刷新槽位（同时带回历史磁盘统计）。
    recent_captures: Vec<crate::system::menu::RecentCaptureItem>,
    history_disk_stats: crate::history::HistoryDiskStats,
    history_summary_slot: HistorySummarySlot,
    /// R8: 异步导出/导入配置结果槽位。
    settings_transfer_result: Arc<Mutex<Option<SettingsTransferResult>>>,
    /// 历史画廊后台任务结果队列。
    history_jobs: Arc<Mutex<Vec<HistoryJob>>>,
    /// R8: 异步文件夹选择对话框回传的默认导出目录。
    picked_export_dir: Arc<Mutex<Option<String>>>,
    /// R4: 异步文件选择对话框回传的默认美化背景图片路径。
    picked_beautify_image: Arc<Mutex<Option<String>>>,
    /// R9: 异步设置落盘序号与串行写锁，避免在 UI 线程同步写盘且保证最新快照胜出。
    settings_save_seq: Arc<AtomicU64>,
    settings_save_lock: Arc<Mutex<()>>,
    settings_save_result: SettingsSaveResultSlot,
    /// R8: 按窗口追踪 winit 原生键盘修饰键（含 Win/Super），用于设置页热键录制直通。
    window_modifiers: HashMap<WindowId, winit::keyboard::ModifiersState>,
    /// 历史写命令按需串行队列（空时不驻留线程，保证 FIFO 落盘与单调快照序号）。
    history_writes: Arc<Mutex<HistoryWriteQueue>>,
    /// 最近已落到 UI 的历史快照序号：丢弃过期乱序快照。
    last_history_payload_seq: u64,
    /// HistoryView IoService 精准唤醒标记：置位后只重绘主中心/历史窗。
    history_wake_pending: Arc<AtomicBool>,
    /// 更新状态机事件推送唤醒标记：合并高频进度通知，零轮询刷新关于页与托盘。
    update_wake_pending: Arc<AtomicBool>,
    /// 最近一次指针交互的逻辑坐标（跨窗口），贴图沿光标位置创建时使用。
    last_cursor: Option<(f64, f64)>,
    gpu: Option<GpuShared>,
    /// 零窗口宽限截止点：到期且无活跃渲染窗时释放 wgpu、系统字体与闲置图标蒙版。
    gpu_release_deadline: Option<Instant>,
    /// 延迟加载的 egui 字体集合；冷启动无窗口时不读取系统大字体。
    fonts: Option<egui::FontDefinitions>,
    /// 创建 `WindowKey::Hub` 时的初始页签。
    pending_hub_tab: Option<HubTab>,
    /// R5: 跨屏窗口截图打开/唤出预览时的目标显示器锚点。
    pending_preview_monitor: Option<crate::capture::geometry::MonitorGeom>,
    settings: crate::settings::StoredSettings,
    theme: Theme,
    system_dark: bool,
    options: NativeOptions,
    resumed: bool,
    tray: Option<tray::NativeTray>,
    monitor_signature: String,
    /// 会话内已知新版本；由更新检查线程经进程级状态同步到托盘菜单。
    known_update: Option<String>,
    /// 录制标注模式：控制条切换，边框窗口据此打开命中测试。
    record_interactive: bool,
    /// 边框窗口当前是否开启指针命中测试（Ready 调框或录制标注时为 true）。
    record_overlay_hittest: bool,
    /// 用户是否通过顶部抓手手动拖动过录屏控制条（开启后保留手动位置）。
    record_control_user_moved: bool,
    /// 录屏异步保存后台任务结果队列。
    record_jobs: Arc<Mutex<Vec<RecordJob>>>,
    /// 是否正在等待异步保存文件对话框/落盘完成。
    record_saving: bool,
    /// 当前裁剪重编码导出取消令牌与实时进度（0..=1000 映射到 0.0..=1.0）。
    record_export_cancel: Arc<AtomicBool>,
    record_export_progress: Arc<std::sync::atomic::AtomicU32>,
    /// 降级平台在标注绘制期间自动暂停录制；退出标注时只恢复这次暂停。
    record_paused_for_draw: bool,
    /// 托盘菜单的录屏状态镜像：会话开始/结束时即时刷新。
    record_active: bool,
    /// 进程入口计时点：启动就绪日志（CROPMARK_STARTUP_TIMING）只读时钟。
    startup_started: Instant,
}

impl NativeApp {
    fn new(
        proxy: EventLoopProxy<NativeEvent>,
        settings: crate::settings::StoredSettings,
        options: NativeOptions,
        startup_started: Instant,
    ) -> Self {
        let hotkey_proxy = proxy.clone();
        let update_wake_pending = Arc::new(AtomicBool::new(false));
        let update_proxy = proxy.clone();
        let update_flag = Arc::clone(&update_wake_pending);
        crate::updates::set_notifier(Arc::new(move || {
            if !update_flag.swap(true, Ordering::AcqRel) {
                wake_event_loop(&update_proxy);
            }
        }));
        Self {
            hotkeys: hotkeys::NativeHotkeys::new(move |id| {
                let _ = hotkey_proxy.send_event(NativeEvent::Hotkey(id));
            }),
            delay_escape: None,
            record_escape: None,
            proxy,
            manager: WindowManager::new(),
            renderers: BTreeMap::new(),
            views: BTreeMap::new(),
            window_keys: HashMap::new(),
            repaint_deadlines: BTreeMap::new(),
            pin_placements: HashMap::new(),
            capture_hidden_pins: HashSet::new(),
            pins_user_hidden: false,
            hidden_pins: BTreeSet::new(),
            pin_menu_target: None,
            pin_menu_focused: false,
            pin_jobs: Arc::new(Mutex::new(Vec::new())),
            preview_jobs: Arc::new(Mutex::new(Vec::new())),
            ocr_job_id: 0,
            ocr_cancel: None,
            pending_silent_direct_ocr: false,
            silent_ocr_cancel: None,
            silent_ocr_jobs: Arc::new(Mutex::new(Vec::new())),
            last_silent_ocr: None,
            history_ocr_indexer: HistoryOcrIndexerState::default(),
            history_ocr_steps: Arc::new(Mutex::new(Vec::new())),
            history_pending_deadline: None,
            recent_captures: Vec::new(),
            history_disk_stats: crate::history::HistoryDiskStats::default(),
            history_summary_slot: Arc::new(Mutex::new(None)),
            settings_transfer_result: Arc::new(Mutex::new(None)),
            history_jobs: Arc::new(Mutex::new(Vec::new())),
            picked_export_dir: Arc::new(Mutex::new(None)),
            picked_beautify_image: Arc::new(Mutex::new(None)),
            settings_save_seq: Arc::new(AtomicU64::new(0)),
            settings_save_lock: Arc::new(Mutex::new(())),
            settings_save_result: Arc::new(Mutex::new(None)),
            window_modifiers: HashMap::new(),
            history_writes: Arc::new(Mutex::new(HistoryWriteQueue::default())),
            last_history_payload_seq: 0,
            history_wake_pending: Arc::new(AtomicBool::new(false)),
            update_wake_pending,
            last_cursor: None,
            gpu: None,
            gpu_release_deadline: None,
            fonts: None,
            pending_hub_tab: None,
            pending_preview_monitor: None,
            theme: Theme::from_settings(&settings),
            settings,
            system_dark: false,
            options,
            resumed: false,
            tray: None,
            monitor_signature: String::new(),
            known_update: None,
            record_interactive: false,
            record_overlay_hittest: false,
            record_control_user_moved: false,
            record_jobs: Arc::new(Mutex::new(Vec::new())),
            record_saving: false,
            record_export_cancel: Arc::new(AtomicBool::new(false)),
            record_export_progress: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            record_paused_for_draw: false,
            record_active: false,
            startup_started,
        }
    }

    /// 首次创建可见窗口时按需加载字体；零窗口冷启动不加载系统大字体。
    fn ensure_fonts(&mut self) -> egui::FontDefinitions {
        if let Some(fonts) = self.fonts.as_ref() {
            return fonts.clone();
        }
        let (fonts, report) = super::fonts::font_definitions();
        for warning in report.warnings {
            log::warn!("{warning}");
        }
        if report.bundled_cjk {
            log::info!("native UI fonts: Inter + bundled Noto Sans SC subset");
        }
        if let Some(path) = report.system_cjk.as_ref() {
            log::info!("native UI system CJK fallback: {}", path.display());
        }
        self.fonts = Some(fonts.clone());
        fonts
    }

    fn schedule_idle_resource_release(&mut self) {
        if self.renderers.is_empty() && (self.gpu.is_some() || self.fonts.is_some()) {
            self.gpu_release_deadline
                .get_or_insert_with(|| Instant::now() + GPU_RELEASE_GRACE);
        }
    }

    fn release_idle_resources(&mut self) {
        if !self.renderers.is_empty() {
            return;
        }
        let had_gpu = self.gpu.take().is_some();
        let had_fonts = self.fonts.take().is_some();
        // 回到托盘时与窗口资源一起释放空闲模型；在途识别由引擎引用计数保护。
        super::ocr::runtime().unload_engine();
        let released_cjk = super::fonts::release_system_cjk();
        let trimmed_icons = super::icons::trim_idle_masks();
        let removed_temp = crate::export_temp::cleanup_expired();
        if had_gpu || had_fonts || released_cjk || trimmed_icons > 0 || removed_temp > 0 {
            log::info!(
                "idle resources released gpu={had_gpu} fonts={had_fonts} system_cjk={released_cjk} trimmed_icons={trimmed_icons} export_temp={removed_temp}"
            );
        }
    }

    /// 按需同步显示器拓扑（替代无窗口待机期每 2 秒空转轮询）。
    fn sync_monitors_if_changed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.settings.capture.multi_monitor {
            return;
        }
        let state = self.menu_state(event_loop);
        let next = monitor_signature(&state);
        if next != self.monitor_signature {
            self.monitor_signature = next;
            let outcome = self.tray.as_ref().map(|tray| tray.refresh(&state));
            if let Some(Err(error)) = outcome {
                self.report_tray_unavailable(error);
            }
            self.clamp_pins(event_loop);
        }
    }

    fn make_history_waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let proxy = self.proxy.clone();
        let flag = Arc::clone(&self.history_wake_pending);
        Arc::new(move || {
            if !flag.swap(true, Ordering::AcqRel) {
                wake_event_loop(&proxy);
            }
        })
    }

    fn settings_view_mut(&mut self) -> Option<&mut SettingsView> {
        let key = if self.views.contains_key(&WindowKey::Hub) {
            WindowKey::Hub
        } else {
            WindowKey::Settings
        };
        self.views.get_mut(&key).and_then(WindowView::settings)
    }

    fn history_view_mut(&mut self) -> Option<&mut HistoryView> {
        let key = if self.views.contains_key(&WindowKey::Hub) {
            WindowKey::Hub
        } else {
            WindowKey::History
        };
        self.views.get_mut(&key).and_then(WindowView::history)
    }

    fn redraw_settings_host(&self) {
        self.request_redraw(WindowKey::Hub);
        self.request_redraw(WindowKey::Settings);
    }

    fn redraw_history_host(&self) {
        self.request_redraw(WindowKey::Hub);
        self.request_redraw(WindowKey::History);
    }

    /// 当前 native 菜单状态：设置快照 + winit 显示器 + 运行时标志。
    fn menu_state(&mut self, event_loop: &ActiveEventLoop) -> MenuState {
        let mut state = MenuState::from_settings(&self.settings);
        let mut monitor_geoms = Vec::new();
        state.monitors = event_loop
            .available_monitors()
            .map(|monitor| {
                let position = monitor.position();
                let size = monitor.size();
                let name = monitor.name().unwrap_or_else(|| "display".to_string());
                monitor_geoms.push(crate::capture::geometry::MonitorGeom::from_physical(
                    name.clone(),
                    position.x,
                    position.y,
                    size.width,
                    size.height,
                    monitor.scale_factor(),
                ));
                MenuMonitor {
                    key: format!(
                        "{}|{}|{}|{}|{}",
                        name, position.x, position.y, size.width, size.height
                    ),
                    width: size.width,
                    height: size.height,
                }
            })
            .collect();
        crate::host::set_native_monitors(monitor_geoms);
        // 录屏状态以核心会话为准：开始/停止控制条后托盘同步切换「停止并保存」。
        let recording_active =
            crate::capture::session::recording_active(&crate::capture::CaptureHost);
        self.record_active = recording_active;
        state.recording_active = recording_active;
        state.click_through = crate::pin::has_click_through();
        state.has_closed_pins = crate::pin::has_closed_pins();
        state.pin_count = crate::pin::native_pin_count();
        state.pins_hidden = self.effective_pins_hidden();
        state.known_update = self.known_update.clone();
        state.recent_captures = self.recent_captures.clone();
        menu::set_state(state.clone());
        state
    }

    fn install_tray(&mut self, event_loop: &ActiveEventLoop) {
        let state = self.menu_state(event_loop);
        self.monitor_signature = monitor_signature(&state);
        match tray::install_native_guarded(&state) {
            Ok(tray) => {
                log::info!("native tray installed");
                crate::context::mark_tray_available();
                self.tray = Some(tray);
            }
            Err(error) => self.report_tray_unavailable(error),
        }
    }

    /// 托盘安装或重建失败：进程上下文与设置窗口同步为无托盘状态，
    /// 不再只写日志。应用继续运行，热键与设置内的退出入口保持可用。
    fn report_tray_unavailable(&mut self, error: String) {
        log::warn!("native tray unavailable: {error}");
        crate::context::mark_tray_unavailable();
        if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub) {
            hub.set_tray_available(false);
        }
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::Settings)
            .and_then(WindowView::settings)
        {
            view.set_tray_available(false);
        }
        self.redraw_settings_host();
    }

    /// 设置窗口/主中心初次创建/重新创建时灌入运行时反馈（热键注册失败、无托盘）。
    /// 这些状态来自 [`crate::context`]，窗口晚于注册创建时也不会丢。
    fn seed_settings_feedback(&mut self) {
        let registration = crate::context::hotkey_registration();
        let tray_available = crate::context::tray_available();
        if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub) {
            hub.set_tray_available(tray_available);
        }
        if let Some(view) = self.settings_view_mut() {
            view.set_hotkey_errors(registration.hotkeys, registration.errors);
            view.set_tray_available(tray_available);
        }
    }

    /// 设置变化后只更新模型（显示器沿用上次结果），避免每次保存都查询显示器。
    fn refresh_tray_from_settings(&mut self) {
        let previous = menu::state();
        let mut state = MenuState::from_settings(&self.settings);
        state.monitors = previous.monitors;
        let recording_active =
            crate::capture::session::recording_active(&crate::capture::CaptureHost);
        self.record_active = recording_active;
        state.recording_active = recording_active;
        state.click_through = crate::pin::has_click_through();
        state.has_closed_pins = crate::pin::has_closed_pins();
        state.pin_count = crate::pin::native_pin_count();
        state.pins_hidden = self.effective_pins_hidden();
        state.known_update = self.known_update.clone();
        state.recent_captures = self.recent_captures.clone();
        menu::set_state(state.clone());
        let outcome = self.tray.as_ref().map(|tray| tray.refresh(&state));
        if let Some(Err(error)) = outcome {
            self.report_tray_unavailable(error);
        }
    }

    /// 异步刷新托盘「最近 5 条截图」摘要与历史磁盘占用统计，不阻塞 UI 线程。
    fn refresh_history_summary_async(&self) {
        let Some(context) = crate::context::get() else {
            return;
        };
        let dir = context.paths.history_dir();
        let slot = Arc::clone(&self.history_summary_slot);
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let outcome = crate::host::spawn_blocking(move || {
                let recent = crate::history::recent_entries(
                    &dir,
                    crate::system::menu::RECENT_CAPTURES_MAX,
                )
                .into_iter()
                .map(|entry| crate::system::menu::RecentCaptureItem {
                    label: format_recent_capture_label(&entry),
                    id: entry.id,
                })
                .collect::<Vec<_>>();
                let stats = crate::history::disk_usage(&dir);
                (recent, stats)
            })
            .await;
            if let Ok(summary) = outcome {
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(summary);
                }
                wake_event_loop(&proxy);
            }
        });
    }

    /// 遇到截屏、录屏或前台 OCR 时立即取消历史后台 OCR 索引，让出全部 CPU 与 ONNX 引擎锁（R6）。
    fn cancel_history_ocr_indexer(&mut self) {
        self.history_ocr_indexer.cancel();
    }

    /// 计划空闲后执行一条历史库离线 OCR 后台索引。
    fn schedule_history_ocr_idle(&mut self, delay: Duration) {
        self.history_ocr_indexer.schedule(
            self.settings.history.ocr_index_enabled,
            Instant::now(),
            delay,
        );
    }

    /// 启动一条静默直接区域 OCR 后台任务（不打开预览窗，不污染 `ocr::runtime().last`）。
    fn start_silent_direct_ocr(&mut self, frame: crate::capture::buffer::Frame) {
        self.cancel_history_ocr_indexer();
        if let Some(prev) = self.silent_ocr_cancel.take() {
            prev.store(true, Ordering::Release);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.silent_ocr_cancel = Some(Arc::clone(&cancel));
        let jobs = Arc::clone(&self.silent_ocr_jobs);
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("cropmark-silent-ocr".into())
            .spawn(move || {
                let result =
                    super::ocr::recognize_detached_with_progress(&frame, &mut |_| {}, &cancel);
                if let Ok(mut guard) = jobs.lock() {
                    guard.push(SilentOcrJob { frame, result });
                }
                wake_event_loop(&proxy);
            });
        if spawned.is_err() {
            self.silent_ocr_cancel = None;
            crate::capture::ui::show_toast_with_tone(
                &crate::capture::CaptureHost,
                &i18n::t("error.capture.thread_failed"),
                super::toast::ToastTone::Danger,
            );
        }
    }

    fn poll_silent_ocr_jobs(&mut self, event_loop: &ActiveEventLoop) {
        let jobs = self
            .silent_ocr_jobs
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        for job in jobs {
            self.silent_ocr_cancel = None;
            match job.result {
                Ok(doc) => {
                    let text = if crate::ocr::hit::panel_text_for(&doc.full_text).is_some() {
                        doc.full_text.clone()
                    } else {
                        let all = crate::ocr::hit::all_indices(&doc.spans);
                        crate::ocr::hit::join_spans(&doc.spans, &all)
                    };
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        self.show_toast_payload(
                            event_loop,
                            super::toast::ToastPayload::new(
                                crate::ocr::OcrError::NoText.user_message(),
                                super::toast::ToastTone::Warning,
                            ),
                        );
                        continue;
                    }
                    match crate::clipboard::copy_text(trimmed) {
                        Ok(()) => {
                            let excerpt = format_ocr_excerpt(trimmed, 48);
                            self.last_silent_ocr = Some((job.frame, doc));
                            self.show_toast_payload(
                                event_loop,
                                super::toast::ToastPayload::with_action(
                                    i18n::tp(
                                        "toast.direct_ocr_copied",
                                        &[("excerpt", &excerpt)],
                                    ),
                                    super::toast::ToastTone::Success,
                                    super::toast::ToastAction::OpenOcrInspector,
                                ),
                            );
                        }
                        Err(error) => {
                            self.show_toast_payload(
                                event_loop,
                                super::toast::ToastPayload::new(
                                    error.user_message(),
                                    super::toast::ToastTone::Danger,
                                ),
                            );
                        }
                    }
                }
                Err(crate::ocr::OcrError::Cancelled) => {}
                Err(error) => {
                    self.show_toast_payload(
                        event_loop,
                        super::toast::ToastPayload::new(
                            error.user_message(),
                            super::toast::ToastTone::Warning,
                        ),
                    );
                }
            }
        }
    }

    fn poll_history_ocr_and_summary(&mut self, event_loop: &ActiveEventLoop) {
        let summary = self
            .history_summary_slot
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some((recent, stats)) = summary {
            let recent_changed = self.recent_captures != recent;
            self.recent_captures = recent;
            self.history_disk_stats = stats;
            if let Some(view) = self.settings_view_mut() {
                view.set_history_disk_stats(stats);
            }
            if let Some(view) = self.history_view_mut() {
                view.set_disk_stats(stats);
            }
            self.redraw_settings_host();
            self.redraw_history_host();
            if recent_changed {
                self.refresh_tray_from_settings();
            }
        }

        let steps = self
            .history_ocr_steps
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        let now = Instant::now();
        for step in steps {
            match self.history_ocr_indexer.on_step(
                step,
                self.settings.history.ocr_index_enabled,
                now,
            ) {
                HistoryOcrStepAction::Stale { .. } => {}
                HistoryOcrStepAction::IndexedOne => {
                    if let Some(view) = self.history_view_mut() {
                        view.request_reload();
                    }
                    self.refresh_history_summary_async();
                }
                HistoryOcrStepAction::IdleComplete {
                    manual_rebuild_completed,
                } => {
                    self.refresh_history_summary_async();
                    if manual_rebuild_completed {
                        self.show_toast_payload(
                            event_loop,
                            super::toast::ToastPayload::new(
                                i18n::t("history.ocr_index_rebuilt"),
                                super::toast::ToastTone::Success,
                            ),
                        );
                    }
                }
                HistoryOcrStepAction::Stopped => {}
            }
        }
    }

    fn maybe_start_history_ocr_step(&mut self, now: Instant) {
        let busy = self.record_active
            || self.ocr_cancel.is_some()
            || self.silent_ocr_cancel.is_some()
            || crate::capture::native_overlay::shell_is_active();
        let Some((generation, cancel)) = self.history_ocr_indexer.try_start(
            self.settings.history.ocr_index_enabled,
            now,
            busy,
        ) else {
            return;
        };
        let Some(context) = crate::context::get() else {
            self.history_ocr_indexer.on_spawn_failed(generation);
            return;
        };
        let dir = context.paths.history_dir();
        let steps = Arc::clone(&self.history_ocr_steps);
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("cropmark-history-ocr-index".into())
            .spawn(move || {
                let kind = (|| -> HistoryOcrStepKind {
                    if cancel.load(Ordering::Acquire) {
                        return HistoryOcrStepKind::Stopped;
                    }
                    let Some(entry) = crate::history::next_unindexed_entry(&dir) else {
                        return HistoryOcrStepKind::IdleComplete;
                    };
                    let Ok(frame) = crate::history::load_entry_frame(&dir, &entry.id) else {
                        if cancel.load(Ordering::Acquire) {
                            return HistoryOcrStepKind::Stopped;
                        }
                        let _ = crate::history::set_entry_ocr_text(&dir, &entry.id, None);
                        return HistoryOcrStepKind::IndexedOne;
                    };
                    match super::ocr::recognize_detached_with_progress(&frame, &mut |_| {}, &cancel)
                    {
                        Ok(doc) => {
                            if cancel.load(Ordering::Acquire) {
                                return HistoryOcrStepKind::Stopped;
                            }
                            let text = if crate::ocr::hit::panel_text_for(&doc.full_text).is_some()
                            {
                                doc.full_text
                            } else {
                                let all = crate::ocr::hit::all_indices(&doc.spans);
                                crate::ocr::hit::join_spans(&doc.spans, &all)
                            };
                            let _ = crate::history::set_entry_ocr_text(
                                &dir,
                                &entry.id,
                                Some(text.as_str()),
                            );
                            HistoryOcrStepKind::IndexedOne
                        }
                        Err(crate::ocr::OcrError::NoText) => {
                            if cancel.load(Ordering::Acquire) {
                                return HistoryOcrStepKind::Stopped;
                            }
                            let _ = crate::history::set_entry_ocr_text(&dir, &entry.id, None);
                            HistoryOcrStepKind::IndexedOne
                        }
                        Err(crate::ocr::OcrError::Cancelled)
                        | Err(crate::ocr::OcrError::MissingModels) => HistoryOcrStepKind::Stopped,
                        Err(_) => {
                            if cancel.load(Ordering::Acquire) {
                                return HistoryOcrStepKind::Stopped;
                            }
                            let _ = crate::history::set_entry_ocr_text(&dir, &entry.id, None);
                            HistoryOcrStepKind::IndexedOne
                        }
                    }
                })();
                if let Ok(mut guard) = steps.lock() {
                    guard.push(HistoryOcrStep { generation, kind });
                }
                wake_event_loop(&proxy);
            });
        if spawned.is_err() {
            self.history_ocr_indexer.on_spawn_failed(generation);
        }
    }

    fn update_history_pending_deadline(&mut self, pending: Option<&crate::history::PendingUndoPayload>) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.history_pending_deadline = pending.map(|p| {
            let wait_ms = p.expires_at.saturating_sub(now_ms).saturating_add(60);
            Instant::now() + Duration::from_millis(wait_ms)
        });
    }

    /// 将托盘录制状态（红点图标、提示与菜单项）与核心录屏会话对齐；状态变更时返回 `true`。
    fn sync_tray_recording_state(&mut self) -> bool {
        let active = crate::capture::session::recording_active(&crate::capture::CaptureHost);
        let mut state = menu::state();
        if !reconcile_tray_recording_state(&mut self.record_active, &mut state, active) {
            return false;
        }
        menu::set_state(state.clone());
        if let Some(Err(error)) = self.tray.as_ref().map(|tray| tray.refresh(&state)) {
            self.report_tray_unavailable(error);
        }
        true
    }

    fn apply_hotkeys(&mut self) {
        let errors = self.hotkeys.apply(&self.settings.hotkeys);
        // 注册失败进入设置窗口/主中心（OS 占用/权限），不再只写日志。
        let hotkeys = self.settings.hotkeys.clone();
        if let Some(view) = self.settings_view_mut() {
            view.set_hotkey_errors(hotkeys, errors);
        }
        self.redraw_settings_host();
    }

    fn is_about_card_visible(&self) -> bool {
        if self
            .renderers
            .get(&WindowKey::Hub)
            .is_some_and(|renderer| renderer.window().is_visible().unwrap_or(false))
        {
            if let Some(WindowView::Hub(hub)) = self.views.get(&WindowKey::Hub) {
                return hub.active_tab == HubTab::Settings && hub.settings.is_about_card_visible();
            }
        }
        if self
            .renderers
            .get(&WindowKey::Settings)
            .is_some_and(|renderer| renderer.window().is_visible().unwrap_or(false))
        {
            if let Some(WindowView::Settings(settings)) = self.views.get(&WindowKey::Settings) {
                return settings.is_about_card_visible();
            }
        }
        false
    }

    /// 同步进程级更新状态机到托盘、关于页更新卡片、后台非阻塞 Toast 及安装退出请求。
    fn sync_update_state(&mut self, event_loop: &ActiveEventLoop) {
        self.update_wake_pending.store(false, Ordering::Release);
        if crate::updates::take_quit_requested() {
            event_loop.exit();
            return;
        }
        if let Some(toast) = crate::updates::take_pending_toast() {
            if !self.is_about_card_visible() {
                self.show_toast_payload(
                    event_loop,
                    super::toast::ToastPayload::new(toast, super::toast::ToastTone::Danger),
                );
            }
        }
        let next_known = crate::updates::known_update_snapshot().map(|known| known.version);
        if next_known != self.known_update {
            self.known_update = next_known;
            self.refresh_tray_from_settings();
        }
        let snapshot = crate::updates::snapshot();
        let changed = self
            .settings_view_mut()
            .is_some_and(|view| view.set_update_snapshot(snapshot));
        if changed {
            self.redraw_settings_host();
        }
    }

    /// 主中心/设置窗口初次创建时灌入当前更新状态快照。
    fn seed_settings_update_state(&mut self) {
        let snapshot = crate::updates::snapshot();
        if self
            .settings_view_mut()
            .is_some_and(|view| view.set_update_snapshot(snapshot))
        {
            self.redraw_settings_host();
        }
    }

    /// 启动静默检查：由统一状态机在 4 秒延迟后执行，不打断用户手动检查或安装。
    fn spawn_startup_update_check(&self) {
        if !self.settings.update.check_on_startup {
            return;
        }
        crate::updates::start_startup_check();
    }

    /// 打开 Cropmark Hub → 设置 → 关于页，并同步当前更新卡片状态（零模态阻塞）。
    fn open_hub_about(&mut self, event_loop: &ActiveEventLoop, arm_confirm: bool) {
        if let Err(error) = self.open_hub(event_loop, HubTab::Settings) {
            log::error!("open hub about failed: {error}");
            return;
        }
        let snapshot = crate::updates::snapshot();
        if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub) {
            hub.open_settings_section(super::settings::Section::About);
            hub.settings.set_update_snapshot(snapshot);
            if arm_confirm {
                hub.settings.arm_update_install_confirm();
            }
        }
        self.request_redraw(WindowKey::Hub);
    }

    /// 托盘「检查更新」：直达主中心设置→关于页并触发非阻塞状态机检查。
    fn start_update_check(&mut self, event_loop: &ActiveEventLoop) {
        self.open_hub_about(event_loop, false);
        crate::updates::start_check();
        self.sync_update_state(event_loop);
    }

    /// 托盘「下载新版本」：直达主中心设置→关于页并展开内联二次确认栏。
    fn start_update_action(&mut self, event_loop: &ActiveEventLoop) {
        self.open_hub_about(event_loop, true);
        self.sync_update_state(event_loop);
    }

    fn product_ui_visible(&self) -> bool {
        [
            WindowKey::Hub,
            WindowKey::Settings,
            WindowKey::History,
            WindowKey::Preview,
            WindowKey::Guide,
            WindowKey::CaptureError,
        ]
        .into_iter()
        .any(|key| {
            self.renderers
                .get(&key)
                .is_some_and(|renderer| renderer.window().is_visible().unwrap_or(false))
        })
    }

    fn is_product_window(key: WindowKey) -> bool {
        matches!(
            key,
            WindowKey::Hub
                | WindowKey::Settings
                | WindowKey::History
                | WindowKey::Preview
                | WindowKey::Guide
                | WindowKey::CaptureError
        )
    }

    fn sync_activation_policy(&self) {
        if self.product_ui_visible() {
            crate::front::native_promote();
        } else if !crate::capture::native_overlay::shell_is_active() {
            crate::front::native_demote();
        }
    }

    /// 统一将历史/设置/引导入口路由至单一主中心窗口 `WindowKey::Hub` 的对应页签。
    fn open_hub(&mut self, event_loop: &ActiveEventLoop, tab: HubTab) -> Result<(), NativeError> {
        match self.manager.request_open(WindowKey::Hub) {
            OpenAction::Create(_) => {
                self.pending_hub_tab = Some(tab);
                let result = self.create_window(event_loop, WindowKey::Hub);
                self.pending_hub_tab = None;
                if result.is_err() {
                    self.manager.closed(WindowKey::Hub);
                }
                result
            }
            OpenAction::Reveal(_) => {
                if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub) {
                    hub.select_tab(tab);
                }
                self.reveal_window(event_loop, WindowKey::Hub);
                Ok(())
            }
        }
    }

    fn open_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        key: WindowKey,
    ) -> Result<(), NativeError> {
        if let Some(tab) = HubTab::from_window_key(key) {
            return self.open_hub(event_loop, tab);
        }
        match self.manager.request_open(key) {
            OpenAction::Create(_) => {
                let result = self.create_window(event_loop, key);
                if result.is_err() {
                    self.manager.closed(key);
                }
                result
            }
            OpenAction::Reveal(_) => {
                self.reveal_window(event_loop, key);
                Ok(())
            }
        }
    }

    fn create_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        key: WindowKey,
    ) -> Result<(), NativeError> {
        let spec = key.spec();
        let placement = self.pin_placements.remove(&key);
        let initial_size = placement.map(|placement| placement.size).unwrap_or((
            f64::from(spec.initial_size.0),
            f64::from(spec.initial_size.1),
        ));
        let mut attributes = Window::default_attributes()
            .with_title(key.title())
            .with_resizable(spec.resizable)
            .with_decorations(spec.decorations)
            .with_transparent(spec.transparent)
            .with_visible(false)
            .with_active(spec.focus_on_create)
            .with_window_level(if spec.always_on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
        if let Some(placement) = placement {
            if let Some(scale) = placement.physical_scale {
                let ((px, py), (pw, ph)) = window_effects::logical_to_physical_rect(
                    placement.position,
                    placement.size,
                    scale,
                );
                attributes = attributes
                    .with_position(PhysicalPosition::new(px, py))
                    .with_inner_size(PhysicalSize::new(pw, ph));
            } else {
                attributes = attributes
                    .with_position(LogicalPosition::new(
                        placement.position.0,
                        placement.position.1,
                    ))
                    .with_inner_size(LogicalSize::new(placement.size.0, placement.size.1));
            }
        } else {
            attributes =
                attributes.with_inner_size(LogicalSize::new(initial_size.0, initial_size.1));
        }
        if let Some((width, height)) = spec.min_size {
            attributes = attributes.with_min_inner_size(LogicalSize::new(width, height));
        }
        // 贴图最小尺寸由 1x 逻辑尺寸（或折叠态 64×64）动态决定；固定值会压制小图的 1:1/最小缩放。
        if matches!(key, WindowKey::Pin(_)) {
            if let Some(pin) = crate::pin::native_pin(key.label().as_ref()) {
                let (width, height) = crate::pin::pin_min_size_for_state(&pin.state);
                attributes = attributes
                    .with_min_inner_size(LogicalSize::new(width, height))
                    .with_resizable(!pin.state.collapsed && !pin.state.locked);
            }
        }
        #[cfg(windows)]
        let use_no_redirection = {
            use winit::platform::windows::WindowAttributesExtWindows;
            attributes = attributes.with_skip_taskbar(spec.skip_taskbar);
            // Windows DX12 使用 DirectComposition Visual 交换链呈现透明窗口；
            // 禁用 GDI 重定向位图可避免圆角浮层与半透明贴图出现黑角或 GDI 残影。
            // 若已回退到非 DX12 后端（如 GL），保持重定向位图以兼容 WGL 与 WS_EX_LAYERED。
            let enable = spec.transparent
                && self
                    .gpu
                    .as_ref()
                    .is_none_or(|gpu| gpu.adapter.get_info().backend == wgpu::Backend::Dx12);
            if enable {
                attributes = attributes.with_no_redirection_bitmap(true);
            }
            enable
        };
        #[cfg(not(windows))]
        {
            // Linux X11 的任务栏隐藏走 EWMH，winit 创建属性没有对应接口；
            // 窗口创建后由 `window_effects` 应用（贴图统一走 apply_pin_effects）。
        }

        let mut window = Arc::new(
            event_loop
                .create_window(attributes.clone())
                .map_err(|error| NativeError(format!("创建窗口 {} 失败: {error}", key.label())))?,
        );
        #[cfg(not(windows))]
        if spec.skip_taskbar && !matches!(key, WindowKey::Pin(_)) {
            window_effects::set_skip_taskbar(&window, true);
        }

        if spec.decorations {
            window.set_theme(window_theme_override(self.theme.mode));
        }

        if self.theme.mode == ThemeMode::System {
            if let Some(theme) = window.theme() {
                self.system_dark = theme == winit::window::Theme::Dark;
            }
        }

        self.gpu_release_deadline = None;
        let fonts = self.ensure_fonts();
        let init = RenderInit {
            event_loop,
            proxy: &self.proxy,
            theme: self.theme,
            system_dark: self.system_dark,
            fonts: &fonts,
        };
        let renderer = match self.gpu.as_ref() {
            Some(gpu) => WindowRenderer::new(gpu, window.clone(), &init, spec.transparent)?,
            None => match WindowRenderer::create_first(window.clone(), &init, spec.transparent) {
                Ok((renderer, gpu)) => {
                    #[cfg(windows)]
                    let (renderer, gpu) = if use_no_redirection
                        && gpu.adapter.get_info().backend != wgpu::Backend::Dx12
                    {
                        // 首窗是透明窗且最终回退到非 DX12（如 GL）：重建无 WS_EX_NOREDIRECTIONBITMAP
                        // 的隐藏窗口，确保 WGL 呈现与 WS_EX_LAYERED 透明回退均可用。
                        use winit::platform::windows::WindowAttributesExtWindows;
                        drop(renderer);
                        let fallback_attrs = attributes.with_no_redirection_bitmap(false);
                        window = Arc::new(event_loop.create_window(fallback_attrs).map_err(
                            |error| NativeError(format!("创建窗口 {} 失败: {error}", key.label())),
                        )?);
                        let renderer =
                            WindowRenderer::new(&gpu, window.clone(), &init, spec.transparent)?;
                        (renderer, gpu)
                    } else {
                        (renderer, gpu)
                    };
                    self.gpu = Some(gpu);
                    renderer
                }
                Err(first_err) => {
                    #[cfg(windows)]
                    if use_no_redirection {
                        use winit::platform::windows::WindowAttributesExtWindows;
                        let fallback_attrs = attributes.with_no_redirection_bitmap(false);
                        window = Arc::new(event_loop.create_window(fallback_attrs).map_err(
                            |error| NativeError(format!("创建窗口 {} 失败: {error}", key.label())),
                        )?);
                        let (renderer, gpu) =
                            WindowRenderer::create_first(window.clone(), &init, spec.transparent)?;
                        self.gpu = Some(gpu);
                        renderer
                    } else {
                        return Err(first_err);
                    }
                    #[cfg(not(windows))]
                    {
                        return Err(first_err);
                    }
                }
            },
        };
        self.renderers.insert(key, renderer);

        self.window_keys.insert(window.id(), key);
        if key == WindowKey::Hub {
            let tab = self.pending_hub_tab.unwrap_or(HubTab::History);
            let waker = self.make_history_waker();
            self.views.entry(key).or_insert_with(|| {
                let mut hub = HubView::new(
                    tab,
                    self.settings.clone(),
                    crate::autostart::current_state(),
                    crate::context::tray_available(),
                );
                hub.set_history_waker(waker);
                WindowView::Hub(hub)
            });
            self.seed_settings_feedback();
            self.seed_settings_update_state();
            let stats = self.history_disk_stats;
            if let Some(view) = self.settings_view_mut() {
                view.set_history_disk_stats(stats);
            }
            self.sync_hub_pins();
            self.refresh_history_summary_async();
        } else {
            self.views
                .entry(key)
                .or_insert_with(|| WindowView::new(key, &self.settings, self.theme));
        }
        if key == WindowKey::Settings {
            self.seed_settings_feedback();
            self.seed_settings_update_state();
            let stats = self.history_disk_stats;
            if let Some(view) = self.settings_view_mut() {
                view.set_history_disk_stats(stats);
            }
            self.refresh_history_summary_async();
        }
        if key == WindowKey::History {
            let waker = self.make_history_waker();
            if let Some(view) = self
                .views
                .get_mut(&WindowKey::History)
                .and_then(WindowView::history)
            {
                view.set_wake_callback(waker);
            }
        }
        if matches!(key, WindowKey::Pin(_)) {
            window_effects::apply_pin_effects(&window);
            self.seed_pin_view(key);
            self.sync_pin_window_opacity(key.label().as_ref());
        } else if key == WindowKey::PinMenu {
            window_effects::apply_pin_effects(&window);
        } else if spec.transparent {
            window_effects::apply_transparent_window(&window);
        }
        if key == WindowKey::Preview {
            self.seed_preview_view(key);
        }
        if key == WindowKey::Scroll {
            window_effects::set_content_protected(&window, true);
            place_scroll_control(&window);
            self.sync_scroll_view(key);
        }
        if key == WindowKey::RecordControl {
            window_effects::set_content_protected(&window, true);
            self.record_control_user_moved = false;
            self.sync_record_view(key);
            let desired_height = self.record_control_desired_height();
            place_record_control(&window, desired_height);
        }
        if key == WindowKey::RecordOverlay {
            window_effects::set_content_protected(&window, true);
            if let Some(view) = self
                .views
                .get_mut(&WindowKey::RecordOverlay)
                .and_then(WindowView::record_border)
            {
                view.set_pointer_screen(None);
            }
            place_record_overlay(&window);
            self.sync_record_border(key);
            let hittest = self.record_overlay_should_hit_test();
            self.record_overlay_hittest = hittest;
            let _ = window.set_cursor_hittest(hittest);
        }
        if key == WindowKey::QuickAccess {
            window_effects::set_content_protected(&window, true);
        }
        self.manager.created(key);
        if key == WindowKey::Toast {
            place_toast_bottom_right(&window, event_loop);
        } else if key == WindowKey::QuickAccess {
            place_quick_access_corner(&window, event_loop, self.settings.quick_access.corner);
        } else if key == WindowKey::Preview {
            if let Some(target_monitor) = self.pending_preview_monitor.take() {
                center_on_target_monitor(&window, &target_monitor);
            } else {
                center_on_current_monitor(&window);
            }
        } else if placement.is_none()
            && !matches!(
                key,
                WindowKey::Pin(_)
                    | WindowKey::PinMenu
                    | WindowKey::RecordOverlay
                    | WindowKey::QuickAccess
            )
            && !(key == WindowKey::Scroll && crate::ui::scroll::placement().is_some())
            && !(key == WindowKey::RecordControl && crate::ui::record::control_bounds().is_some())
        {
            center_on_current_monitor(&window);
        }
        // R8: 产品窗口显示与聚焦之前先执行 native_promote（macOS 切 Regular 并激活），
        // 确保窗口首帧即可成为 Key Window 并激活 NSTextInputContext 支持中文输入法。
        if Self::is_product_window(key) {
            crate::front::native_promote();
        }
        window.set_visible(true);
        if key == WindowKey::Scroll {
            restore_scroll_focus(&window);
        }
        crate::host::set_native_window_visible(key, true);
        if spec.focus_on_create
            || (key == WindowKey::RecordControl && self.record_control_needs_focus())
        {
            window.focus_window();
        }
        window.request_redraw();
        self.sync_activation_policy();
        log::info!("native window created: {}", key.label());
        Ok(())
    }

    /// 贴图窗口创建/唤出时把核心快照灌进视图：状态、图片与入口能力。
    fn seed_pin_view(&mut self, key: WindowKey) {
        let label = key.label().into_owned();
        let Some(pin) = crate::pin::native_pin(&label) else {
            return;
        };
        let frame = crate::pin::native_frame(&label).ok();
        let count = crate::pin::native_pin_count();
        let has_closed = crate::pin::has_closed_pins();
        let options =
            crate::pin::native_options(&self.settings.pin, crate::context::tray_available());
        let surface_alpha = self
            .renderers
            .get(&key)
            .is_none_or(WindowRenderer::supports_surface_alpha);
        if let Some(view) = self.views.get_mut(&key).and_then(WindowView::pin) {
            view.set_surface_alpha(surface_alpha);
            view.set_state(pin.state);
            view.set_options(options);
            view.set_pin_count(count);
            view.set_has_closed_pins(has_closed);
            if let Some(frame) = frame {
                view.set_frame(frame);
            }
        }
        self.request_redraw(key);
    }

    /// 当交换链不支持透明表面时回退窗口级透明度，避免双层叠乘透明度。
    fn sync_pin_window_opacity(&mut self, label: &str) {
        let Some(key) = WindowKey::from_label(label) else {
            return;
        };
        let Some(pin) = crate::pin::native_pin(label) else {
            return;
        };
        let Some(renderer) = self.renderers.get(&key) else {
            return;
        };
        let surface_alpha = renderer.supports_surface_alpha();
        if !surface_alpha {
            let _ = window_effects::set_window_opacity(renderer.window(), pin.state.opacity);
        }
        if let Some(view) = self.views.get_mut(&key).and_then(WindowView::pin) {
            view.set_surface_alpha(surface_alpha);
        }
    }

    /// 同步主中心「活跃贴图」管理面板摘要。
    fn sync_hub_pins(&mut self) {
        let pins = crate::pin::native_pins();
        let summaries: Vec<super::hub::HubPinSummary> = pins
            .into_iter()
            .map(|pin| {
                let key = WindowKey::from_label(pin.label());
                let hidden = key.is_some_and(|k| self.hidden_pins.contains(&k))
                    || (self.pins_user_hidden && key.is_some_and(|k| !self.capture_hidden_pins.contains(&k)));
                let zoom_percent = (pin.state.window_width
                    / pin.state.logical_width.max(f64::EPSILON)
                    * 100.0)
                    .round()
                    .clamp(1.0, 999.0) as u32;
                let opacity_percent = (pin.state.opacity * 100.0).round().clamp(1.0, 100.0) as u32;
                super::hub::HubPinSummary {
                    label: pin.state.label,
                    width: pin.state.logical_width.round().max(1.0) as u32,
                    height: pin.state.logical_height.round().max(1.0) as u32,
                    opacity_percent,
                    zoom_percent,
                    click_through: pin.state.click_through,
                    collapsed: pin.state.collapsed,
                    locked: pin.state.locked,
                    hidden,
                    group_number: pin.state.group_number,
                    grouped: pin.state.grouped,
                }
            })
            .collect();
        let has_closed = crate::pin::has_closed_pins();
        if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub) {
            hub.sync_pins(summaries, has_closed);
            self.request_redraw(WindowKey::Hub);
        }
    }

    /// 只同步状态（编组/穿透/缩放/缩略图/锁定/透明度），不重拉像素。
    fn refresh_pin_view(&mut self, label: &str) {
        let Some(key) = WindowKey::from_label(label) else {
            return;
        };
        let Some(pin) = crate::pin::native_pin(label) else {
            return;
        };
        let count = crate::pin::native_pin_count();
        let has_closed = crate::pin::has_closed_pins();
        if let Some(view) = self.views.get_mut(&key).and_then(WindowView::pin) {
            view.set_state(pin.state);
            view.set_pin_count(count);
            view.set_has_closed_pins(has_closed);
        }
        self.request_redraw(key);
        self.sync_hub_pins();
    }

    /// 状态与画面一起刷新（旋转/翻转/文本样式/再标注回写）。
    fn refresh_pin_frame(&mut self, label: &str) {
        let Some(key) = WindowKey::from_label(label) else {
            return;
        };
        let Some(pin) = crate::pin::native_pin(label) else {
            return;
        };
        let frame = crate::pin::native_frame(label).ok();
        let count = crate::pin::native_pin_count();
        let has_closed = crate::pin::has_closed_pins();
        if let Some(view) = self.views.get_mut(&key).and_then(WindowView::pin) {
            view.set_state(pin.state);
            view.set_pin_count(count);
            view.set_has_closed_pins(has_closed);
            if let Some(frame) = frame {
                view.set_frame(frame);
            }
        }
        self.request_redraw(key);
        self.sync_hub_pins();
    }

    fn refresh_all_pin_views(&mut self) {
        let labels: Vec<String> = crate::pin::native_pins()
            .into_iter()
            .map(|pin| pin.label().to_owned())
            .collect();
        for label in labels {
            self.refresh_pin_view(&label);
        }
        self.sync_hub_pins();
    }

    /// 把核心几何应用到窗口：位置 + 逻辑尺寸。缩放/旋转/缩略图/锁定/编组联动共用。
    fn apply_pin_geometry(&self, pin: &crate::pin::NativePin) {
        self.apply_pin_geometry_with_scale(pin, None);
    }

    fn apply_pin_geometry_with_scale(
        &self,
        pin: &crate::pin::NativePin,
        physical_scale: Option<f64>,
    ) {
        let Some(key) = WindowKey::from_label(pin.label()) else {
            return;
        };
        let Some(renderer) = self.renderers.get(&key) else {
            return;
        };
        let window = renderer.window();
        window.set_resizable(!pin.state.collapsed && !pin.state.locked);
        let (min_width, min_height) = crate::pin::pin_min_size_for_state(&pin.state);
        window.set_min_inner_size(Some(LogicalSize::new(min_width, min_height)));
        #[cfg(not(target_os = "macos"))]
        {
            let scale = physical_scale
                .unwrap_or_else(|| window.scale_factor())
                .max(f64::EPSILON);
            let ((px, py), (pw, ph)) = window_effects::logical_to_physical_rect(
                pin.position,
                (pin.state.window_width, pin.state.window_height),
                scale,
            );
            window.set_outer_position(PhysicalPosition::new(px, py));
            let _ = window.request_inner_size(PhysicalSize::new(pw, ph));
        }
        #[cfg(target_os = "macos")]
        {
            let _ = physical_scale;
            window.set_outer_position(LogicalPosition::new(pin.position.0, pin.position.1));
            let _ = window.request_inner_size(LogicalSize::new(
                pin.state.window_width,
                pin.state.window_height,
            ));
        }
        window.request_redraw();
    }

    /// 打开（或唤出）一张贴图窗口。几何通过 `pin_placements` 在显示前应用，
    /// 避免窗口先居中再跳到光标处的闪烁。
    fn open_pin_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        pin: crate::pin::NativePin,
    ) -> Result<(), NativeError> {
        self.open_pin_window_with_scale(event_loop, pin, None)
    }

    fn open_pin_window_with_scale(
        &mut self,
        event_loop: &ActiveEventLoop,
        pin: crate::pin::NativePin,
        physical_scale: Option<f64>,
    ) -> Result<(), NativeError> {
        let slot = u32::try_from(pin.slot + 1)
            .map_err(|_| NativeError(format!("贴图槽位非法: {}", pin.slot)))?;
        let key = WindowKey::Pin(slot);
        debug_assert_eq!(key.label().as_ref(), pin.label());
        self.hidden_pins.remove(&key);
        self.pin_placements.insert(
            key,
            PinPlacement {
                position: pin.position,
                size: (pin.state.window_width, pin.state.window_height),
                physical_scale,
            },
        );
        let result = if self.renderers.contains_key(&key) {
            self.apply_pin_geometry_with_scale(&pin, physical_scale);
            self.seed_pin_view(key);
            self.sync_pin_window_opacity(pin.label());
            self.reveal_window(event_loop, key);
            Ok(())
        } else {
            self.open_window(event_loop, key)
        };
        if result.is_ok() {
            self.refresh_all_pin_views();
            self.refresh_tray_click_through();
        }
        result
    }

    /// 启动恢复：设置开启时从索引重建贴图并打开窗口；已关闭的贴图不在索引
    /// 里，不会重现。
    fn restore_pins(&mut self, event_loop: &ActiveEventLoop) {
        if !self.settings.pin.restore {
            log::debug!("pin restore skipped kind=disabled");
            return;
        }
        let areas = self.monitor_areas(event_loop);
        let pins = crate::pin::native_restore_pins(&areas);
        for pin in pins {
            if let Err(error) = self.open_pin_window(event_loop, pin) {
                log::warn!("restore pin window failed: {error}");
            }
        }
        self.refresh_tray_click_through();
    }

    /// 显示器布局变化后把越界贴图拉回可见区；只调整位置，不改尺寸。
    fn clamp_pins(&mut self, event_loop: &ActiveEventLoop) {
        let areas = self.monitor_areas(event_loop);
        for pin in crate::pin::native_clamp_pins(&areas) {
            let label = pin.label().to_owned();
            self.apply_pin_geometry(&pin);
            self.refresh_pin_view(&label);
        }
    }

    fn pin_note(&mut self, label: &str, text: impl Into<String>, is_error: bool) {
        let Some(key) = WindowKey::from_label(label) else {
            return;
        };
        if let Some(view) = self.views.get_mut(&key).and_then(WindowView::pin) {
            view.note(text, is_error);
        }
        self.request_redraw(key);
    }

    fn finish_pin_note(&mut self, label: &str, result: Result<String, String>) {
        match result {
            Ok(text) => {
                if !text.is_empty() {
                    self.pin_note(label, text, false);
                }
            }
            Err(text) => self.pin_note(label, text, true),
        }
    }

    /// 全部显示器逻辑矩形（左上原点、Y 向下），用于恢复/钳制贴图。
    fn monitor_areas(&self, event_loop: &ActiveEventLoop) -> Vec<(f64, f64, f64, f64)> {
        event_loop
            .available_monitors()
            .map(|monitor| {
                let scale = monitor.scale_factor().max(f64::EPSILON);
                let position = monitor.position().to_logical::<f64>(scale);
                let size = monitor.size().to_logical::<f64>(scale);
                (position.x, position.y, size.width, size.height)
            })
            .collect()
    }

    /// 光标所在显示器的工作区；没有窗口可查询时退回第一块显示器的全尺寸。
    fn pin_work_area(&self, event_loop: &ActiveEventLoop) -> Option<(f64, f64, f64, f64)> {
        let window = self
            .renderers
            .values()
            .next()
            .map(|renderer| renderer.window().clone());
        if let Some(window) = window {
            if let Some(area) = work_area::cursor_work_area(&window, event_loop) {
                return Some((area.position.0, area.position.1, area.size.0, area.size.1));
            }
        }
        self.monitor_areas(event_loop).into_iter().next()
    }

    /// 光标所在显示器的缩放因子；没有光标/显示器信息时退回第一块显示器。
    /// 剪贴板文本贴图按该缩放排版，窗口逻辑尺寸与视觉大小在 DPI 间一致。
    fn pin_scale(&self, event_loop: &ActiveEventLoop) -> f64 {
        let cursor = self.last_cursor;
        let monitor = event_loop.available_monitors().find(|monitor| {
            let Some((x, y)) = cursor else {
                return false;
            };
            let scale = monitor.scale_factor().max(f64::EPSILON);
            let position = monitor.position().to_logical::<f64>(scale);
            let size = monitor.size().to_logical::<f64>(scale);
            x >= position.x
                && y >= position.y
                && x < position.x + size.width
                && y < position.y + size.height
        });
        monitor
            .or_else(|| event_loop.available_monitors().next())
            .map(|monitor| monitor.scale_factor().max(f64::EPSILON))
            .unwrap_or(1.0)
    }

    fn show_pin_toast(&self, message: String, tone: super::toast::ToastTone) {
        if !message.trim().is_empty() {
            crate::capture::ui::show_toast_with_tone(
                &crate::capture::CaptureHost,
                &message,
                tone,
            );
        }
    }

    /// 实时查询系统光标位置与目标显示器工作区/缩放（R1 异构 DPI 与全局热键贴图定位修复）。
    fn resolve_pin_cursor_target(&self, event_loop: &ActiveEventLoop) -> ResolvedPinTarget {
        if let Some(target) = window_effects::query_cursor_monitor_target(event_loop) {
            return ResolvedPinTarget {
                cursor: Some(target.cursor_logical),
                work: Some(target.work_logical),
                scale: target.scale,
                physical_scale: target.physical_space.then_some(target.scale),
            };
        }
        let scale = self.pin_scale(event_loop);
        let work = self.pin_work_area(event_loop);
        ResolvedPinTarget {
            cursor: self.last_cursor,
            work,
            scale,
            physical_scale: None,
        }
    }

    /// native 剪贴板贴图：实时读取 OS 指针与目标屏缩放，读取剪贴板图片/图片文件/色值/文本并建窗。
    fn pin_from_clipboard(&mut self, event_loop: &ActiveEventLoop) {
        let target = self.resolve_pin_cursor_target(event_loop);
        let text_style = crate::clipboard::text_render::TextRenderStyle {
            theme: self.settings.pin.text_theme,
            size: self.settings.pin.text_size,
        };
        match crate::pin::native_pin_from_clipboard(
            target.scale,
            target.cursor,
            target.work,
            text_style,
        ) {
            Ok(result) => {
                if let Err(error) =
                    self.open_pin_window_with_scale(event_loop, result.pin, target.physical_scale)
                {
                    log::error!("clipboard pin window failed: {error}");
                    self.show_pin_toast(
                        i18n::tp("error.pin.window_create", &[("error", &error.to_string())]),
                        super::toast::ToastTone::Danger,
                    );
                }
                if result.truncated {
                    crate::capture::ui::show_toast_key_params(
                        &crate::capture::CaptureHost,
                        "clipboard.hint.truncated",
                        &[(
                            "lines",
                            &crate::clipboard::text_render::MAX_LINES.to_string(),
                        )],
                    );
                } else if result.downsampled {
                    self.show_pin_toast(
                        i18n::tp(
                            "clipboard.hint.downsampled",
                            &[(
                                "side",
                                &crate::clipboard::read::MAX_IMAGE_FILE_SIDE.to_string(),
                            )],
                        ),
                        super::toast::ToastTone::Info,
                    );
                }
            }
            Err(message) => self.show_pin_toast(message, super::toast::ToastTone::Warning),
        }
    }

    /// R5: 将拖入主中心的本地图片文件在后台解码并按真实光标位置生成贴图（超 8K 安全降采样）。
    fn pin_from_dropped_file(&mut self, event_loop: &ActiveEventLoop, path: std::path::PathBuf) {
        if !crate::clipboard::read::is_supported_image_path(&path) {
            self.show_pin_toast(
                i18n::t("clipboard.hint.unsupported"),
                super::toast::ToastTone::Warning,
            );
            return;
        }
        let target = self.resolve_pin_cursor_target(event_loop);
        let cursor = target.cursor;
        let work = target.work;
        let physical_scale = target.physical_scale;
        let jobs = self.pin_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let result = match crate::host::spawn_blocking(move || {
                crate::clipboard::read::load_image_file(&path).and_then(|(frame, downsampled)| {
                    crate::pin::native_open_pin(frame, None, cursor, work)
                        .map(|pin| (pin, downsampled))
                })
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(()) => Err(i18n::t("error.capture.thread_failed")),
            };
            Self::push_pin_job(
                &jobs,
                &proxy,
                PinJob::DroppedFile {
                    result,
                    physical_scale,
                },
            );
        });
    }

    /// 静默抓取后的贴图：读取会话保留帧（含 TTL 校验）后按实时光标位置建窗；失败只提示。
    fn pin_retained(&mut self, event_loop: &ActiveEventLoop) {
        let frame = match crate::capture::session::current_preview_frame(&crate::capture::CaptureHost)
        {
            Ok(frame) => frame,
            Err(error) => {
                self.show_pin_toast(error.user_message(), super::toast::ToastTone::Warning);
                return;
            }
        };
        let target = self.resolve_pin_cursor_target(event_loop);
        match crate::pin::native_open_pin(frame, None, target.cursor, target.work) {
            Ok(pin) => {
                if let Err(error) =
                    self.open_pin_window_with_scale(event_loop, pin, target.physical_scale)
                {
                    log::error!("retained pin window failed: {error}");
                    self.show_pin_toast(
                        i18n::tp("error.pin.window_create", &[("error", &error.to_string())]),
                        super::toast::ToastTone::Danger,
                    );
                }
            }
            Err(message) => self.show_pin_toast(message, super::toast::ToastTone::Danger),
        }
    }

    /// 贴图滚轮缩放的锚点：窗口逻辑原点 + 窗口内坐标。
    fn pin_zoom_anchor(&self, label: &str, local: egui::Vec2) -> Option<(f64, f64)> {
        crate::pin::native_pin(label).map(|pin| {
            (
                pin.position.0 + f64::from(local.x),
                pin.position.1 + f64::from(local.y),
            )
        })
    }

    fn reveal_window(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        if let Some(renderer) = self.renderers.get(&key) {
            let window = renderer.window().clone();
            if key == WindowKey::Preview {
                if let Some(target_monitor) = self.pending_preview_monitor.take() {
                    center_on_target_monitor(&window, &target_monitor);
                }
            }
            // R8: 唤出产品窗前先切 Regular 并激活应用，避免 macOS 下首帧失去 Key Window / IME 上下文。
            if Self::is_product_window(key) {
                crate::front::native_promote();
            }
            window.set_minimized(false);
            window.set_visible(true);
            crate::host::set_native_window_visible(key, true);
            if key.spec().focus_on_create {
                window.focus_window();
            }
            window.request_redraw();
            self.manager.created(key);
            self.sync_activation_policy();
            if key == WindowKey::Hub {
                if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub) {
                    hub.request_history_reload_if_active();
                }
                self.sync_hub_pins();
            }
            if key == WindowKey::History {
                if let Some(view) = self
                    .views
                    .get_mut(&WindowKey::History)
                    .and_then(WindowView::history)
                {
                    view.request_reload();
                }
            }
            if matches!(key, WindowKey::Pin(_)) {
                self.seed_pin_view(key);
            }
            if key == WindowKey::Preview {
                self.seed_preview_view(key);
            }
            if key == WindowKey::Scroll {
                window_effects::set_content_protected(&window, true);
                place_scroll_control(&window);
                restore_scroll_focus(&window);
                self.sync_scroll_view(key);
            }
            if key == WindowKey::RecordControl {
                window_effects::set_content_protected(&window, true);
                self.sync_record_view(key);
                let desired_height = self.record_control_desired_height();
                place_record_control(&window, desired_height);
                if self.record_control_needs_focus() {
                    window.focus_window();
                }
            }
            if key == WindowKey::RecordOverlay {
                window_effects::set_content_protected(&window, true);
                if let Some(view) = self
                    .views
                    .get_mut(&WindowKey::RecordOverlay)
                    .and_then(WindowView::record_border)
                {
                    view.set_pointer_screen(None);
                }
                place_record_overlay(&window);
                self.sync_record_border(key);
                let hittest = self.record_overlay_should_hit_test();
                self.record_overlay_hittest = hittest;
                let _ = window.set_cursor_hittest(hittest);
            }
            return;
        }
        // 记录还在但渲染器已丢失（例如创建中途失败）：重建一次。
        self.manager.closed(key);
        if let Err(error) = self.create_window(event_loop, key) {
            log::error!("reveal {} failed: {error}", key.label());
        }
    }

    fn close_window(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        // 贴图窗口的「关闭」是产品语义：删索引/内容、整组关闭、销毁窗口。
        // 窗口规格里的 `Hide` 只服务于抓取隐藏复用，用户关闭不能走它。
        if matches!(key, WindowKey::Pin(_)) {
            self.close_pin_window(event_loop, key);
            return;
        }
        match self.manager.request_close(key) {
            CloseAction::None => {}
            CloseAction::Hide(_) => self.hide_window(key),
            CloseAction::Destroy(_) => self.destroy_window(event_loop, key),
        }
    }

    /// 关闭贴图（编组时整组）。核心先删除索引与 PNG，再销毁对应窗口，
    /// 顺序保证「已关闭的贴图不会因恢复重现」。
    fn close_pin_window(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        let label = key.label().into_owned();
        let closed = crate::pin::native_close_pin(&label);
        if closed.is_empty() {
            if self.pin_menu_target.as_deref() == Some(label.as_str()) {
                self.close_window(event_loop, WindowKey::PinMenu);
            }
            self.destroy_window(event_loop, key);
        } else {
            for closed_label in closed {
                if self.pin_menu_target.as_deref() == Some(closed_label.as_str()) {
                    self.close_window(event_loop, WindowKey::PinMenu);
                }
                if let Some(closed_key) = WindowKey::from_label(&closed_label) {
                    self.destroy_window(event_loop, closed_key);
                }
            }
        }
        if crate::pin::native_pin_count() == 0 {
            self.pins_user_hidden = false;
        }
        self.refresh_all_pin_views();
        self.refresh_tray_click_through();
    }

    /// 抓取前隐藏：保留窗口、视图与渲染器，取消/结束抓取后 `Open` 直接唤回。
    /// 不写 onboarding 状态，也不移除任何产品窗状态。
    fn hide_window(&mut self, key: WindowKey) {
        debug_assert_eq!(disposal_for_capture_hide(key), WindowDisposal::Hide);
        if key == WindowKey::CaptureDelay {
            self.disarm_delay_escape();
        }
        if key == WindowKey::Toast {
            self.last_silent_ocr = None;
        }
        let Some(renderer) = self.renderers.get(&key) else {
            return;
        };
        renderer.window().set_visible(false);
        crate::host::set_native_window_visible(key, false);
        self.manager.hidden(key);
        self.repaint_deadlines.remove(&key);
        self.sync_activation_policy();
        log::info!("native window hidden for reuse: {}", key.label());
    }

    fn destroy_window(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        if key == WindowKey::CaptureDelay {
            self.disarm_delay_escape();
        }
        if key == WindowKey::Toast {
            self.last_silent_ocr = None;
        }
        if matches!(key, WindowKey::RecordControl | WindowKey::RecordOverlay) {
            self.disarm_record_escape();
            if key == WindowKey::RecordControl
                && !session::recording_active(&crate::capture::CaptureHost)
            {
                self.record_export_cancel.store(true, Ordering::SeqCst);
                crate::ui::record::clear_parked_preview();
            }
            if self.sync_tray_recording_state() && key == WindowKey::RecordOverlay {
                self.request_redraw(WindowKey::RecordControl);
            }
        }
        #[cfg(target_os = "macos")]
        if key == WindowKey::Scroll {
            crate::capture::native_overlay::disarm_scroll_focus_restore();
        }
        let finish_hub_onboarding = key == WindowKey::Hub
            && self
                .views
                .get(&WindowKey::Hub)
                .is_some_and(|view| matches!(view, WindowView::Hub(hub) if hub.should_finish_onboarding()));
        crate::host::set_native_window_visible(key, false);
        if let Some(renderer) = self.renderers.remove(&key) {
            self.window_modifiers.remove(&renderer.window().id());
        }
        self.views.remove(&key);
        self.window_keys.retain(|window_id, value| {
            if *value == key {
                self.window_modifiers.remove(window_id);
                false
            } else {
                true
            }
        });
        self.repaint_deadlines.remove(&key);
        self.pin_placements.remove(&key);
        self.capture_hidden_pins.remove(&key);
        self.hidden_pins.remove(&key);
        if disposal_finishes_onboarding(WindowDisposal::Destroy, key) || finish_hub_onboarding {
            self.finish_onboarding();
        }
        // 预览关闭：再标注来源贴图恢复置顶；内容由确认路径决定（取消不改图）。
        // 关闭后清空会话，避免保留帧/标注在托盘常驻期间驻留内存。
        if key == WindowKey::Preview {
            self.cancel_preview_ocr_job();
            self.finish_native_pin_edit();
            session::close_preview(&crate::capture::CaptureHost);
        }
        if key == WindowKey::PinMenu {
            self.pin_menu_target = None;
            self.pin_menu_focused = false;
        }
        if matches!(key, WindowKey::Pin(_)) {
            if crate::pin::native_pin_count() == 0 {
                self.pins_user_hidden = false;
            }
            self.refresh_tray_click_through();
        }
        self.manager.closed(key);
        self.sync_activation_policy();
        self.schedule_idle_resource_release();
        log::info!("native window closed: {}", key.label());
        if self.options.exit_when_empty && self.renderers.is_empty() {
            event_loop.exit();
        }
    }

    /// 再标注预览关闭后把来源贴图重新置顶；取消不修改贴图内容。
    fn finish_native_pin_edit(&mut self) {
        let Some(label) = crate::capture::session::writeback_target(&crate::capture::CaptureHost)
        else {
            return;
        };
        let Some(key) = WindowKey::from_label(&label) else {
            return;
        };
        if let Some(renderer) = self.renderers.get(&key) {
            renderer.window().set_window_level(WindowLevel::AlwaysOnTop);
            renderer.window().request_redraw();
        }
    }

    fn sync_scroll_view(&mut self, key: WindowKey) {
        let status = crate::capture::scroll::get_scroll_status();
        let Some(view) = self.views.get_mut(&key).and_then(WindowView::scroll) else {
            return;
        };
        let prev_rev = view.preview_revision();
        view.apply_status(status.clone());
        if status.is_some() {
            if let Some(preview) = crate::capture::scroll::get_scroll_preview_if_newer(prev_rev) {
                view.apply_preview(Some(preview));
            } else if prev_rev == 0 {
                if let Some(preview) = crate::capture::scroll::get_scroll_preview() {
                    view.apply_preview(Some(preview));
                }
            }
        }
        // 控制窗首次拿到状态即视为可交互；核心据此开始自动滚动宽限计时。
        if view.take_ready_signal() {
            crate::capture::scroll::scroll_control_ready();
        }
    }

    fn scroll_note(&mut self, text: impl Into<String>, is_error: bool) {
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::Scroll)
            .and_then(WindowView::scroll)
        {
            view.note(text, is_error);
        }
        self.request_redraw(WindowKey::Scroll);
    }

    fn record_overlay_should_hit_test(&self) -> bool {
        if self.record_interactive {
            return true;
        }
        crate::capture::session::with_recording(&crate::capture::CaptureHost, |recording| {
            recording.status().phase == crate::record::RecordingPhase::Ready
        })
        .unwrap_or(false)
    }

    fn record_control_needs_focus(&self) -> bool {
        let ready = crate::capture::session::with_recording(
            &crate::capture::CaptureHost,
            |recording| recording.status().phase == crate::record::RecordingPhase::Ready,
        )
        .unwrap_or(false);
        let confirming = self
            .views
            .get(&WindowKey::RecordControl)
            .is_some_and(|view| matches!(view, WindowView::Record(record) if record.confirming_discard()));
        ready || confirming
    }

    fn sync_record_overlay_hittest(&mut self, phase: Option<crate::record::RecordingPhase>) {
        let should_hit = self.record_interactive || phase == Some(crate::record::RecordingPhase::Ready);
        if should_hit != self.record_overlay_hittest {
            self.record_overlay_hittest = should_hit;
            if let Some(renderer) = self.renderers.get(&WindowKey::RecordOverlay) {
                let _ = renderer.window().set_cursor_hittest(should_hit);
            }
        }
    }

    fn sync_record_escape(&mut self, phase: Option<crate::record::RecordingPhase>) {
        if phase == Some(crate::record::RecordingPhase::Countdown) {
            self.arm_record_escape();
        } else {
            self.disarm_record_escape();
        }
    }

    fn sync_record_view(&mut self, key: WindowKey) {
        // 自动停止/抓帧持续失败由 worker 自己收尾；控制条轮询到这里时把
        // 已完成产物转成预览并提示，失败则取出会话显示错误，避免窗口悬挂。
        self.collect_finished_recording();
        let (status, input_overlay_flags) = crate::capture::session::with_recording(
            &crate::capture::CaptureHost,
            |recording| {
                (
                    recording.status(),
                    (recording.highlight_clicks(), recording.show_keystrokes()),
                )
            },
        )
        .map(|(s, f)| (Some(s), Some(f)))
        .unwrap_or((None, None));
        let phase = status.as_ref().map(|item| item.phase);
        self.sync_record_escape(phase);
        self.sync_record_overlay_hittest(phase);
        self.sync_tray_recording_state();
        let pending = crate::ui::record::pending_views(&crate::record::pending_recordings());
        let settings = self.settings.recording;
        let interactive = self.record_interactive;
        let parked = crate::ui::record::parked_preview();
        let capabilities = crate::ui::record::native_capabilities();
        let export_progress = self.record_saving.then(|| {
            self.record_export_progress.load(Ordering::Relaxed) as f32 / 1000.0
        });
        let Some(view) = self.views.get_mut(&key).and_then(WindowView::record) else {
            return;
        };
        view.set_capabilities(capabilities);
        if let Some((clicks, keys)) = input_overlay_flags {
            view.set_input_overlay(clicks, keys);
        }
        view.set_exporting_progress(export_progress);
        view.sync(status, pending, interactive, settings);
        if let Some(output) = parked {
            view.set_preview(crate::ui::record::preview_info(&output));
        } else {
            // 新录制已将上一段移入待保存列表，释放旧播放器和预览状态。
            view.clear_preview();
        }
    }

    /// worker 到达 Finished/Failed 时没有任何回调；控制条轮询负责收尾。
    /// Finished 带产物 → 暂存为预览、提示自动停止或中断；Failed → 取出
    /// 会话、显示错误并允许关闭。临时文件由预览丢弃/保存链路处理。
    fn collect_finished_recording(&mut self) {
        use crate::record::RecordingPhase;
        let phase = crate::capture::session::with_recording(
            &crate::capture::CaptureHost,
            |recording| recording.status().phase,
        );
        let Some(phase) = phase else {
            return;
        };
        if !matches!(phase, RecordingPhase::Finished | RecordingPhase::Failed) {
            return;
        }
        let Some(recording) =
            crate::capture::session::take_recording_session(&crate::capture::CaptureHost)
        else {
            return;
        };
        self.reset_record_annotation();
        match phase {
            RecordingPhase::Finished => match recording.stop() {
                Ok(output) => {
                    if let Some((message, is_error)) = crate::ui::record::stop_notice(&output) {
                        self.record_note(message.clone(), is_error);
                        let tone = if is_error {
                            super::toast::ToastTone::Danger
                        } else {
                            super::toast::ToastTone::Warning
                        };
                        crate::capture::ui::show_toast_with_tone(
                            &crate::capture::CaptureHost,
                            &message,
                            tone,
                        );
                    }
                    crate::ui::record::park_preview(output);
                }
                Err(error) => self.record_note(error.user_message(), true),
            },
            RecordingPhase::Failed => {
                let message = recording
                    .status()
                    .error
                    .unwrap_or_else(|| i18n::t("record.status.failed"));
                // 失败没有可取产物：丢弃会话让 worker/Drop 清理临时文件。
                recording.cancel();
                drop(recording);
                self.record_note(message, true);
            }
            _ => {}
        }
        self.sync_tray_recording_state();
        self.request_redraw(WindowKey::RecordControl);
    }

    fn sync_record_border(&mut self, key: WindowKey) {
        let region = crate::ui::record::hud_region();
        let monitor_size = crate::ui::record::hud_monitor()
            .map(|monitor| (monitor.physical_width, monitor.physical_height));
        let capture_insets = crate::ui::record::overlay_capture_insets();
        let overlay_origin = self
            .renderers
            .get(&key)
            .and_then(|renderer| {
                let window = renderer.window();
                let scale = window.scale_factor().max(f64::EPSILON);
                window.outer_position().ok().map(|pos| {
                    let logical = pos.to_logical::<f64>(scale);
                    (logical.x, logical.y)
                })
            })
            .or_else(|| crate::ui::record::overlay_bounds().map(|(x, y, _, _)| (x, y)))
            .unwrap_or((0.0, 0.0));
        let (phase, countdown_ms, annotations) = crate::capture::session::with_recording(
            &crate::capture::CaptureHost,
            |recording| {
                let status = recording.status();
                (Some(status.phase), status.countdown_ms, recording.annotations())
            },
        )
        .unwrap_or((None, None, Vec::new()));
        self.sync_record_escape(phase);
        self.sync_record_overlay_hittest(phase);
        self.sync_tray_recording_state();
        let interactive = self.record_interactive;
        let capture_protected = window_effects::content_protection_supported();
        let Some(view) = self.views.get_mut(&key).and_then(WindowView::record_border) else {
            return;
        };
        view.set_context(region);
        view.set_layout(monitor_size, overlay_origin, capture_insets, capture_protected);
        view.set_phase(phase);
        view.set_countdown_ms(countdown_ms);
        view.set_interactive(interactive);
        // 选区阶段带入的标注是本次录制的初始状态；标注模式中不同步，避免
        // 覆盖用户正在画的内容。退出标注模式后运行时已回写，也不会丢。
        view.seed_annotations(annotations);
    }

    fn record_note(&mut self, text: impl Into<String>, is_error: bool) {
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::RecordControl)
            .and_then(WindowView::record)
        {
            view.note(text, is_error);
        }
        self.request_redraw(WindowKey::RecordControl);
    }

    fn record_clear_notice(&mut self) {
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::RecordControl)
            .and_then(WindowView::record)
        {
            view.clear_notice();
        }
        self.request_redraw(WindowKey::RecordControl);
    }

    fn handle_scroll_commands(&mut self, commands: Vec<super::scroll::ScrollCommand>) {
        use super::scroll::ScrollCommand;
        for command in commands {
            let result = match command {
                ScrollCommand::Start => crate::capture::scroll::start_scroll_capture(),
                ScrollCommand::Pause => crate::capture::scroll::pause_scroll_capture(),
                ScrollCommand::Resume => crate::capture::scroll::resume_scroll_capture(),
                ScrollCommand::Undo => crate::capture::scroll::undo_scroll_segment(),
                ScrollCommand::Finish => crate::capture::scroll::finish_scroll_capture(),
                ScrollCommand::FinishCopy => crate::capture::scroll::finish_scroll_capture_with(
                    crate::capture::scroll::ScrollFinishAction::Copy,
                ),
                ScrollCommand::FinishQuickSave => {
                    crate::capture::scroll::finish_scroll_capture_with(
                        crate::capture::scroll::ScrollFinishAction::QuickSave,
                    )
                }
                ScrollCommand::Cancel => {
                    crate::capture::scroll::cancel_scroll_capture();
                    Ok(())
                }
                ScrollCommand::SetAxis(axis) => crate::capture::scroll::set_scroll_axis(axis),
                ScrollCommand::SetAutoScroll(enabled) => {
                    crate::capture::scroll::set_auto_scroll_enabled(enabled);
                    Ok(())
                }
                ScrollCommand::SetAutoFinish(enabled) => {
                    crate::capture::scroll::set_auto_finish_enabled(enabled);
                    Ok(())
                }
                ScrollCommand::StartDrag => {
                    if let Some(renderer) = self.renderers.get(&WindowKey::Scroll) {
                        let _ = renderer.window().drag_window();
                    }
                    Ok(())
                }
            };
            if let Err(error) = result {
                if !error.is_cancelled() {
                    let fallback = match command {
                        ScrollCommand::Start
                        | ScrollCommand::Pause
                        | ScrollCommand::Resume
                        | ScrollCommand::StartDrag
                        | ScrollCommand::SetAutoScroll(_)
                        | ScrollCommand::SetAutoFinish(_) => "scroll.action.start_failed",
                        ScrollCommand::Undo => "scroll.action.undo_failed",
                        ScrollCommand::Finish
                        | ScrollCommand::FinishCopy
                        | ScrollCommand::FinishQuickSave => "scroll.action.finish_failed",
                        ScrollCommand::Cancel => "scroll.action.cancel_failed",
                        ScrollCommand::SetAxis(_) => "scroll.action.axis_failed",
                    };
                    let message = error.user_message();
                    let message = if message.trim().is_empty() {
                        i18n::t(fallback)
                    } else {
                        message
                    };
                    self.scroll_note(message, true);
                }
            }
        }
        self.request_redraw(WindowKey::Scroll);
    }

    fn handle_record_commands(
        &mut self,
        event_loop: &ActiveEventLoop,
        commands: Vec<super::record::RecordCommand>,
    ) {
        use super::record::RecordCommand;
        for command in commands {
            match command {
                RecordCommand::Start => self.record_begin(),
                RecordCommand::Pause => self.record_pause(),
                RecordCommand::Resume => self.record_resume(),
                RecordCommand::Stop => self.record_stop(event_loop),
                RecordCommand::ToggleExpanded => {
                    if let Some(view) = self
                        .views
                        .get_mut(&WindowKey::RecordControl)
                        .and_then(WindowView::record)
                    {
                        view.toggle_expanded();
                    }
                    self.request_redraw(WindowKey::RecordControl);
                }
                RecordCommand::StartDrag => {
                    self.record_control_user_moved = true;
                    if let Some(renderer) = self.renderers.get(&WindowKey::RecordControl) {
                        let _ = renderer.window().drag_window();
                    }
                }
                RecordCommand::SetConfig { format, fps } => {
                    let result = crate::capture::session::with_recording(
                        &crate::capture::CaptureHost,
                        |recording| recording.update_config(format, fps),
                    );
                    match result {
                        Some(Ok(_)) => {
                            self.record_clear_notice();
                            self.request_redraw(WindowKey::RecordControl);
                            self.request_redraw(WindowKey::RecordOverlay);
                        }
                        Some(Err(error)) => self.record_note(error.user_message(), true),
                        None => self.record_note(i18n::t("error.record.not_running"), true),
                    }
                }
                RecordCommand::UpdateRegion(region) => {
                    self.update_record_region(region);
                }
                RecordCommand::SetHighlightClicks(enabled) => {
                    let _ = crate::capture::session::with_recording(
                        &crate::capture::CaptureHost,
                        |recording| recording.set_highlight_clicks(enabled),
                    );
                    self.request_redraw(WindowKey::RecordControl);
                }
                RecordCommand::SetShowKeystrokes(enabled) => {
                    let _ = crate::capture::session::with_recording(
                        &crate::capture::CaptureHost,
                        |recording| recording.set_show_keystrokes(enabled),
                    );
                    self.request_redraw(WindowKey::RecordControl);
                }
                RecordCommand::Annotate(interactive) => {
                    self.set_record_annotating(interactive);
                }
                RecordCommand::SetAnnotations(annotations) => {
                    let _ = crate::capture::session::with_recording(
                        &crate::capture::CaptureHost,
                        |recording| recording.set_annotations(annotations),
                    );
                }
                RecordCommand::CancelExport => {
                    self.record_export_cancel.store(true, Ordering::SeqCst);
                    self.request_redraw(WindowKey::RecordControl);
                }
                RecordCommand::SavePreview => {
                    if self.record_saving {
                        continue;
                    }
                    let export_opts = self
                        .views
                        .get(&WindowKey::RecordControl)
                        .and_then(|view| match view {
                            WindowView::Record(record) => record.preview_export_options(),
                            _ => None,
                        });
                    if let Some(output) = crate::ui::record::take_parked_preview() {
                        self.save_record_output(output, false, export_opts);
                    } else if let Some(recording) =
                        crate::capture::session::take_recording_session(&crate::capture::CaptureHost)
                    {
                        // 自动停止后状态已是 Finished：stop() 立即取回产物。
                        match recording.stop() {
                            Ok(output) => self.save_record_output(output, false, export_opts),
                            Err(error) => self.record_note(error.user_message(), true),
                        }
                    } else {
                        self.record_note(i18n::t("error.record.not_running"), true);
                    }
                    self.sync_tray_recording_state();
                }
                RecordCommand::DiscardPreview => {
                    self.record_export_cancel.store(true, Ordering::SeqCst);
                    let parked = crate::ui::record::take_parked_preview().or_else(|| {
                        // 自动停止刚完成、控制条还没轮询到预览时，丢弃也要能
                        // 取到会话里的产物并删除临时文件。
                        crate::capture::session::take_recording_session(
                            &crate::capture::CaptureHost,
                        )
                        .and_then(|recording| recording.stop().ok())
                    });
                    if let Some(output) = parked {
                        crate::record::discard_recording(&output);
                    }
                    if let Some(view) = self
                        .views
                        .get_mut(&WindowKey::RecordControl)
                        .and_then(WindowView::record)
                    {
                        view.clear_preview();
                        view.clear_notice();
                    }
                    self.sync_tray_recording_state();
                    self.close_record_if_idle(event_loop);
                }
                RecordCommand::RetrySave(path) => {
                    if self.record_saving {
                        continue;
                    }
                    if let Some(output) =
                        crate::record::remove_pending_recording(std::path::Path::new(&path))
                    {
                        self.save_record_output(output, true, None);
                    }
                }
                RecordCommand::DiscardPending(path) => {
                    if let Some(output) =
                        crate::record::remove_pending_recording(std::path::Path::new(&path))
                    {
                        crate::record::discard_recording(&output);
                    }
                    self.close_record_if_idle(event_loop);
                }
                RecordCommand::Close => {
                    self.disarm_record_escape();
                    self.set_record_annotating(false);
                    self.close_record_windows(event_loop);
                }
            }
        }
    }

    fn handle_record_overlay_commands(&mut self, commands: Vec<super::record::RecordCommand>) {
        use super::record::RecordCommand;
        for command in commands {
            match command {
                RecordCommand::Annotate(interactive) => self.set_record_annotating(interactive),
                RecordCommand::SetAnnotations(annotations) => {
                    let _ = crate::capture::session::with_recording(
                        &crate::capture::CaptureHost,
                        |recording| recording.set_annotations(annotations),
                    );
                }
                RecordCommand::UpdateRegion(region) => {
                    self.update_record_region(region);
                }
                _ => {}
            }
        }
    }

    fn record_control_desired_height(&self) -> Option<f32> {
        self.views
            .get(&WindowKey::RecordControl)
            .and_then(|view| match view {
                WindowView::Record(record) => Some(record.desired_height()),
                _ => None,
            })
    }

    fn update_record_region(&mut self, region: crate::record::RecordRegion) {
        let Some(plan) = crate::ui::record::update_hud_region(region) else {
            return;
        };
        let _ = crate::capture::session::with_recording(
            &crate::capture::CaptureHost,
            |recording| recording.update_region(plan.display, plan.capture),
        );
        if let Some(renderer) = self.renderers.get(&WindowKey::RecordOverlay) {
            place_record_overlay(renderer.window());
        }
        if !self.record_control_user_moved {
            let desired_height = self.record_control_desired_height();
            if let Some(renderer) = self.renderers.get(&WindowKey::RecordControl) {
                place_record_control(renderer.window(), desired_height);
            }
        }
        self.request_redraw(WindowKey::RecordOverlay);
        self.request_redraw(WindowKey::RecordControl);
    }

    fn record_begin(&mut self) {
        self.reset_record_annotation();
        let result =
            crate::capture::session::with_recording(&crate::capture::CaptureHost, |recording| {
                recording.begin()
            });
        match result {
            Some(Ok(status)) => {
                self.record_clear_notice();
                self.sync_record_escape(Some(status.phase));
                self.sync_record_overlay_hittest(Some(status.phase));
                self.request_redraw(WindowKey::RecordOverlay);
            }
            Some(Err(error)) => self.record_note(error.user_message(), true),
            None => self.record_note(i18n::t("error.record.not_running"), true),
        }
    }

    fn record_pause(&mut self) {
        let result = crate::capture::session::with_recording(
            &crate::capture::CaptureHost,
            |recording| recording.pause(),
        );
        match result {
            Some(Ok(_)) => self.record_clear_notice(),
            Some(Err(error)) => self.record_note(error.user_message(), true),
            None => self.record_note(i18n::t("error.record.not_running"), true),
        }
    }

    fn record_resume(&mut self) {
        if self.record_paused_for_draw {
            self.record_paused_for_draw = false;
        }
        let result = crate::capture::session::with_recording(
            &crate::capture::CaptureHost,
            |recording| recording.resume(),
        );
        match result {
            Some(Ok(_)) => self.record_clear_notice(),
            Some(Err(error)) => self.record_note(error.user_message(), true),
            None => self.record_note(i18n::t("error.record.not_running"), true),
        }
    }

    fn record_stop(&mut self, event_loop: &ActiveEventLoop) {
        self.disarm_record_escape();
        self.reset_record_annotation();
        let phase =
            crate::capture::session::with_recording(&crate::capture::CaptureHost, |recording| {
                recording.status().phase
            });
        if matches!(
            phase,
            Some(crate::record::RecordingPhase::Ready)
                | Some(crate::record::RecordingPhase::Countdown)
        ) {
            cancel_pre_capture_recording_session();
            if let Some(view) = self
                .views
                .get_mut(&WindowKey::RecordControl)
                .and_then(WindowView::record)
            {
                view.clear_preview();
            }
            self.sync_tray_recording_state();
            self.close_record_windows(event_loop);
            return;
        }
        if phase.is_none() {
            self.sync_tray_recording_state();
            self.record_note(i18n::t("error.record.not_running"), true);
            return;
        }
        // 停止耗时在后台线程；产物回到 UI 线程后由 `present_recording_preview`
        // 暂存并唤起控制条。
        crate::capture::stop_recording_core(crate::capture::CaptureHost);
    }

    fn reset_record_annotation(&mut self) {
        // 即将收尾时不再恢复因绘制而暂停的录制。
        self.record_paused_for_draw = false;
        self.set_record_annotating(false);
    }

    fn set_record_annotating(&mut self, interactive: bool) {
        if self.record_interactive == interactive {
            return;
        }
        let phase = crate::capture::session::with_recording(
            &crate::capture::CaptureHost,
            |recording| recording.status().phase,
        );
        let capabilities = crate::ui::record::native_capabilities();
        self.record_interactive = interactive;
        if interactive && !capabilities.live_overlay && phase == Some(crate::record::RecordingPhase::Recording)
        {
            let paused = crate::capture::session::with_recording(
                &crate::capture::CaptureHost,
                |recording| recording.pause().is_ok(),
            )
            .unwrap_or(false);
            self.record_paused_for_draw = paused;
        } else if !interactive && self.record_paused_for_draw {
            let _ = crate::capture::session::with_recording(
                &crate::capture::CaptureHost,
                |recording| recording.resume(),
            );
            self.record_paused_for_draw = false;
        }
        let hittest = interactive || phase == Some(crate::record::RecordingPhase::Ready);
        self.record_overlay_hittest = hittest;
        if let Some(renderer) = self.renderers.get(&WindowKey::RecordOverlay) {
            let _ = renderer.window().set_cursor_hittest(hittest);
            renderer.window().request_redraw();
        }
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::RecordOverlay)
            .and_then(WindowView::record_border)
        {
            view.set_interactive(interactive);
        }
        self.request_redraw(WindowKey::RecordControl);
        self.request_redraw(WindowKey::RecordOverlay);
    }

    /// 异步原生保存对话框与流式裁剪重编码导出（R6/R7）：
    /// - 预览导出走 `export_trimmed_recording`，支持取消并保留原始临时录像供二次裁剪；
    /// - 失败待保存重试走 `move_output_atomic`。
    fn save_record_output(
        &mut self,
        output: crate::record::RecordingOutput,
        retry: bool,
        export_opts: Option<crate::record::RecordExportOptions>,
    ) {
        self.record_saving = true;
        self.record_export_cancel.store(false, Ordering::SeqCst);
        self.record_export_progress.store(0, Ordering::Relaxed);
        let filter_label = i18n::t("dialog.recordings_filter");
        let title = i18n::t("dialog.save_recording_title");
        let default_name = crate::export::default_capture_file_name(output.format.extension());
        let initial_dir = self
            .settings
            .export
            .existing_directory()
            .map(std::path::Path::to_path_buf);
        let default_quality = self.settings.export.quality;
        let jobs = Arc::clone(&self.record_jobs);
        let cancel = Arc::clone(&self.record_export_cancel);
        let progress_slot = Arc::clone(&self.record_export_progress);
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let mut dialog = rfd::AsyncFileDialog::new()
                .add_filter(filter_label, &[output.format.extension()])
                .set_file_name(default_name)
                .set_title(title);
            if let Some(directory) = initial_dir {
                dialog = dialog.set_directory(directory);
            }
            let job = match dialog.save_file().await {
                None => RecordJob::Cancelled { output, retry },
                Some(file) => {
                    let chosen = file.path().to_path_buf();
                    let progress_proxy = proxy.clone();
                    let outcome = crate::host::spawn_blocking(move || {
                        let target = crate::record::resolve_recording_target(chosen, output.format);
                        if retry {
                            match crate::record::move_output_atomic(&output, &target) {
                                Ok(()) => {
                                    let name = target
                                        .file_name()
                                        .and_then(|name| name.to_str())
                                        .unwrap_or("cropmark")
                                        .to_owned();
                                    let last_dir = target
                                        .parent()
                                        .map(|dir| dir.to_string_lossy().into_owned());
                                    Ok(RecordJob::Saved {
                                        name,
                                        path: target,
                                        last_dir,
                                        kept_preview: None,
                                    })
                                }
                                Err(message) => Err((output, message)),
                            }
                        } else {
                            let opts = export_opts.unwrap_or_else(|| {
                                crate::record::RecordExportOptions::untrimmed(
                                    output.duration_ms,
                                    default_quality,
                                )
                            });
                            match crate::record::export_trimmed_recording(
                                &output,
                                &target,
                                opts,
                                &cancel,
                                |p| {
                                    let scaled = (p.clamp(0.0, 1.0) * 1000.0).round() as u32;
                                    progress_slot.store(scaled, Ordering::Relaxed);
                                    wake_event_loop(&progress_proxy);
                                },
                            ) {
                                Ok(_) => {
                                    let name = target
                                        .file_name()
                                        .and_then(|name| name.to_str())
                                        .unwrap_or("cropmark")
                                        .to_owned();
                                    let last_dir = target
                                        .parent()
                                        .map(|dir| dir.to_string_lossy().into_owned());
                                    Ok(RecordJob::Saved {
                                        name,
                                        path: target,
                                        last_dir,
                                        kept_preview: Some(output),
                                    })
                                }
                                Err(crate::record::RecordExportError::Cancelled) => {
                                    Ok(RecordJob::Cancelled {
                                        output,
                                        retry: false,
                                    })
                                }
                                Err(crate::record::RecordExportError::Failed(message)) => {
                                    Err((output, message))
                                }
                            }
                        }
                    })
                    .await;
                    match outcome {
                        Ok(Ok(job)) => job,
                        Ok(Err((output, message))) => RecordJob::Failed {
                            output,
                            message,
                            retry,
                        },
                        Err(()) => RecordJob::Failed {
                            output: crate::record::RecordingOutput {
                                format: crate::record::RecordFormat::Mp4,
                                temp_path: std::path::PathBuf::new(),
                                width: 0,
                                height: 0,
                                frame_count: 0,
                                duration_ms: 0,
                                fps: 0,
                                auto_stopped: false,
                                interrupted: None,
                            },
                            message: i18n::t("error.capture.export"),
                            retry,
                        },
                    }
                }
            };
            if let Ok(mut guard) = jobs.lock() {
                guard.push(job);
            }
            wake_event_loop(&proxy);
        });
    }

    fn poll_record_jobs(&mut self, event_loop: &ActiveEventLoop) {
        let jobs = self
            .record_jobs
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        if jobs.is_empty() {
            return;
        }
        let control_open =
            self.manager.status(WindowKey::RecordControl) == Some(WindowStatus::Created);
        for job in jobs {
            self.record_saving = false;
            self.record_export_progress.store(0, Ordering::Relaxed);
            match job {
                RecordJob::Saved {
                    name,
                    path,
                    last_dir,
                    kept_preview,
                } => {
                    crate::capture::ui::show_saved_toast(
                        &crate::capture::CaptureHost,
                        &name,
                        path,
                    );
                    if let Some(dir) = last_dir {
                        let mut settings = self.settings.clone();
                        settings.export.last_dir = Some(dir);
                        self.apply_settings(settings, true);
                    }
                    if let Some(output) = kept_preview {
                        if control_open {
                            // 保留原始临时录像供用户二次裁剪与重新导出；直到显式丢弃/关闭才删除。
                            crate::ui::record::park_preview(output);
                            self.record_note(
                                i18n::tp("record.export.saved_keep_hint", &[("name", &name)]),
                                false,
                            );
                        } else {
                            // 导出期间用户已关闭预览控制条，彻底清理临时录像避免落盘泄漏。
                            crate::record::discard_recording(&output);
                        }
                    } else {
                        if let Some(view) = self
                            .views
                            .get_mut(&WindowKey::RecordControl)
                            .and_then(WindowView::record)
                        {
                            view.clear_preview();
                        }
                        self.close_record_if_idle(event_loop);
                    }
                }
                RecordJob::Cancelled { output, retry } => {
                    if retry {
                        crate::record::keep_pending_recording(output);
                    } else if control_open {
                        crate::ui::record::park_preview(output);
                    } else {
                        crate::record::discard_recording(&output);
                    }
                }
                RecordJob::Failed {
                    output,
                    message,
                    retry,
                } => {
                    if !output.temp_path.as_os_str().is_empty() {
                        if retry {
                            crate::record::keep_pending_recording(output);
                        } else if control_open {
                            crate::ui::record::park_preview(output);
                        } else {
                            crate::record::discard_recording(&output);
                        }
                    }
                    if control_open {
                        self.record_note(message, true);
                    }
                }
            }
        }
        if control_open {
            self.request_redraw(WindowKey::RecordControl);
        }
    }

    fn close_record_if_idle(&mut self, event_loop: &ActiveEventLoop) {
        let busy = self.record_saving
            || crate::ui::record::parked_preview().is_some()
            || !crate::record::pending_recordings().is_empty()
            || crate::capture::session::with_recording(
                &crate::capture::CaptureHost,
                |_| true,
            )
            .unwrap_or(false);
        if !busy {
            self.disarm_record_escape();
            self.set_record_annotating(false);
            self.close_record_windows(event_loop);
        }
    }

    fn close_record_windows(&mut self, event_loop: &ActiveEventLoop) {
        self.sync_tray_recording_state();
        self.close_window(event_loop, WindowKey::RecordOverlay);
        self.close_window(event_loop, WindowKey::RecordControl);
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        if self.manager.status(key) != Some(WindowStatus::Created) {
            return;
        }
        match key {
            WindowKey::Scroll => self.sync_scroll_view(key),
            WindowKey::RecordControl => self.sync_record_view(key),
            WindowKey::RecordOverlay => self.sync_record_border(key),
            _ => {}
        }
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        let theme = self.theme;
        let system_dark = self.system_dark;
        let Some(renderer) = self.renderers.get_mut(&key) else {
            return;
        };
        let view = self
            .views
            .entry(key)
            .or_insert_with(|| WindowView::new(key, &self.settings, theme));
        // 同步进来的快照本帧就会绘制，不能让它再触发下一帧轮询。
        view.take_dirty();
        let outcome = renderer.render(gpu, theme, system_dark, |root| {
            views::window_ui(root, key, view)
        });
        let toast_size = view.toast().and_then(|toast| toast.take_size_request());
        let qa_size = view
            .quick_access()
            .and_then(|qa| qa.take_size_request());
        let record_size = view.record().and_then(|record| record.take_size_request());
        let pin_menu_size = view.pin_menu().and_then(|menu| menu.take_size_request());

        if let Some(request) = outcome.request {
            match request {
                ViewRequest::Open(target) => {
                    if target == key {
                        self.reveal_window(event_loop, target);
                    } else if let Err(error) = self.open_window(event_loop, target) {
                        log::error!("open {} failed: {error}", target.label());
                    }
                }
                ViewRequest::Close(target) => self.close_window(event_loop, target),
                ViewRequest::Capture(mode) => {
                    let command = if mode == crate::hotkeys::CaptureMode::Recording {
                        MenuCommand::RecordingStart
                    } else {
                        MenuCommand::Capture {
                            mode,
                            delay: crate::system::menu::DelayChoice::Configured,
                        }
                    };
                    self.handle_menu_command(event_loop, command);
                }
                ViewRequest::DirectOcr => {
                    self.handle_menu_command(event_loop, MenuCommand::DirectOcr);
                }
                ViewRequest::ClipboardPin => {
                    self.handle_menu_command(event_loop, MenuCommand::ClipboardPin);
                }
                ViewRequest::HubPinAction(action) => {
                    self.handle_hub_pin_action(event_loop, action);
                }
                ViewRequest::FinishOnboarding => {
                    let first_time = !self.settings.onboarding_done;
                    self.finish_onboarding();
                    if first_time {
                        self.close_window(event_loop, WindowKey::Hub);
                    } else if let Some(hub) =
                        self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub)
                    {
                        hub.select_tab(HubTab::History);
                        self.request_redraw(WindowKey::Hub);
                    }
                }
                ViewRequest::Quit => event_loop.exit(),
                ViewRequest::ApplyAppearance { mode, accent } => {
                    let mut next = self.settings.clone();
                    next.theme = mode.setting().to_owned();
                    next.accent = accent.setting().to_owned();
                    self.apply_settings(next, true);
                }
                ViewRequest::Settings(commands) => {
                    for command in commands {
                        self.handle_settings_command(event_loop, command);
                    }
                }
                ViewRequest::History(commands) => {
                    self.handle_history_commands(event_loop, commands);
                }
                ViewRequest::Pin(commands) => {
                    self.handle_pin_commands(event_loop, key, commands);
                }
                ViewRequest::PinMenuCommand {
                    target_label,
                    command,
                } => {
                    self.close_window(event_loop, WindowKey::PinMenu);
                    let _ = self.handle_pin_command(event_loop, &target_label, command);
                }
                ViewRequest::Preview(commands) => {
                    if key == WindowKey::Preview {
                        self.handle_preview_commands(event_loop, commands);
                    }
                }
                ViewRequest::Scroll(commands) => {
                    if key == WindowKey::Scroll {
                        self.handle_scroll_commands(commands);
                    }
                }
                ViewRequest::Record(commands) => match key {
                    WindowKey::RecordControl => {
                        self.handle_record_commands(event_loop, commands);
                    }
                    WindowKey::RecordOverlay => {
                        self.handle_record_overlay_commands(commands);
                    }
                    _ => {}
                },
                ViewRequest::QuickAccess(commands) => {
                    self.handle_quick_access_commands(event_loop, commands);
                }
                ViewRequest::ToastAction(action) => {
                    let silent_ocr = if matches!(
                        action,
                        super::toast::ToastAction::OpenOcrInspector
                    ) {
                        self.last_silent_ocr.take()
                    } else {
                        None
                    };
                    self.close_window(event_loop, WindowKey::Toast);
                    match action {
                        super::toast::ToastAction::RevealFile(path) => {
                            if let Err(error) = crate::system::opener::reveal_file(&path) {
                                log::warn!("reveal file failed: {error}");
                                self.show_toast_payload(
                                    event_loop,
                                    super::toast::ToastPayload::new(
                                        i18n::tp("toast.reveal_failed", &[("detail", &error)]),
                                        super::toast::ToastTone::Warning,
                                    ),
                                );
                            }
                        }
                        super::toast::ToastAction::OpenOcrInspector => {
                            if let Some((frame, doc)) = silent_ocr {
                                if let Err(error) = session::adopt_history_frame(
                                    &crate::capture::CaptureHost,
                                    frame,
                                ) {
                                    self.show_toast_payload(
                                        event_loop,
                                        super::toast::ToastPayload::new(
                                            error.user_message(),
                                            super::toast::ToastTone::Warning,
                                        ),
                                    );
                                } else if let Err(error) =
                                    self.open_window(event_loop, WindowKey::Preview)
                                {
                                    log::error!("open preview from silent ocr failed: {error}");
                                } else {
                                    crate::ocr::store_document(
                                        super::ocr::runtime(),
                                        Some(doc.clone()),
                                    );
                                    if let Some(view) = self.preview_view() {
                                        view.show_ocr();
                                        view.apply_ocr(Ok(doc));
                                    }
                                    self.request_redraw(WindowKey::Preview);
                                }
                            }
                        }
                    }
                }
                ViewRequest::RetryCapture(request) => {
                    self.close_window(event_loop, WindowKey::CaptureError);
                    session::retry(&crate::capture::CaptureHost, request);
                }
                ViewRequest::OpenSystemPermissions => {
                    if let Err(error) = crate::system::opener::open_system_permissions() {
                        log::warn!("open system permissions failed: {error}");
                        self.show_toast_payload(
                            event_loop,
                            super::toast::ToastPayload::new(
                                error,
                                super::toast::ToastTone::Warning,
                            ),
                        );
                    }
                }
            }
        }

        // Toast 的三行截断到期后需要展开全文：视图给出目标内尺寸，宿主改变
        // 窗口大小；Resized 到达时再按新的窗口高度重新锚定右下角。
        if let Some(size) = toast_size {
            if let Some(renderer) = self.renderers.get(&key) {
                let _ = renderer
                    .window()
                    .request_inner_size(LogicalSize::new(f64::from(size.x), f64::from(size.y)));
            }
        }
        if let Some(size) = qa_size {
            if key == WindowKey::QuickAccess {
                if let Some(renderer) = self.renderers.get(&WindowKey::QuickAccess) {
                    let _ = renderer
                        .window()
                        .request_inner_size(LogicalSize::new(f64::from(size.x), f64::from(size.y)));
                }
                self.place_quick_access(event_loop);
            }
        }
        if let Some(size) = pin_menu_size {
            if key == WindowKey::PinMenu {
                let area = self.pin_work_area(event_loop);
                if let Some(renderer) = self.renderers.get(&key) {
                    let window = renderer.window();
                    let _ = window.request_inner_size(LogicalSize::new(
                        f64::from(size.x),
                        f64::from(size.y),
                    ));
                    if let (Some(work), Ok(pos)) = (area, window.outer_position()) {
                        let scale = window.scale_factor().max(f64::EPSILON);
                        let logical = pos.to_logical::<f64>(scale);
                        let clamped = clamp_menu_origin(
                            (logical.x, logical.y),
                            (f64::from(size.x), f64::from(size.y)),
                            work,
                        );
                        window.set_outer_position(LogicalPosition::new(clamped.0, clamped.1));
                    }
                }
            }
        }
        if let Some(size) = record_size {
            if key == WindowKey::RecordControl {
                // 控制条在录制区域上方时改为向上展开，展开高度不进入捕获矩形。
                if let Some((x, y, _, _)) =
                    crate::ui::record::control_bounds_for_height(size.y)
                {
                    if let Some(renderer) = self.renderers.get(&key) {
                        renderer
                            .window()
                            .set_outer_position(LogicalPosition::new(x, y));
                    }
                }
            }
            if let Some(renderer) = self.renderers.get(&key) {
                let _ = renderer
                    .window()
                    .request_inner_size(LogicalSize::new(f64::from(size.x), f64::from(size.y)));
            }
        }

        if self.manager.status(key) == Some(WindowStatus::Created)
            && schedule_repaint(
                &mut self.repaint_deadlines,
                key,
                Instant::now(),
                outcome.repaint_delay,
            )
        {
            self.request_redraw(key);
        }
        // 命令可能改变其他视图。只重绘有改动的可见窗口，隐藏窗口在唤回时刷新。
        for (target, view) in &mut self.views {
            if view.take_dirty() && self.manager.status(*target) == Some(WindowStatus::Created) {
                if let Some(renderer) = self.renderers.get(target) {
                    renderer.window().request_redraw();
                }
            }
        }
        if matches!(key, WindowKey::Hub | WindowKey::Settings) {
            self.sync_update_state(event_loop);
        }
    }

    fn handle_settings_command(&mut self, event_loop: &ActiveEventLoop, command: SettingsCommand) {
        match command {
            SettingsCommand::Save(next) => self.apply_settings(next, true),
            SettingsCommand::Autostart(enabled) => {
                let state = crate::autostart::set_enabled(enabled);
                if let Some(view) = self.settings_view_mut() {
                    view.set_autostart(state);
                }
                self.redraw_settings_host();
            }
            SettingsCommand::PruneHistory(limit) => {
                if let Some(context) = crate::context::get() {
                    let dir = context.paths.history_dir();
                    std::thread::spawn(move || {
                        if let Err(error) = crate::history::prune_to_limit(&dir, limit) {
                            log::warn!("history prune failed: {error}");
                        }
                    });
                }
            }
            SettingsCommand::CleanupHistoryOrphans => {
                self.run_history_cleanup_orphans();
            }
            SettingsCommand::RebuildHistoryOcrIndex => {
                self.run_history_rebuild_ocr_index();
            }
            SettingsCommand::ClearHistoryOcrIndex => {
                self.run_history_clear_ocr_index();
            }
            SettingsCommand::ExportSettings => {
                let snapshot = self.settings.clone();
                let slot = Arc::clone(&self.settings_transfer_result);
                let proxy = self.proxy.clone();
                crate::host::spawn(async move {
                    let dialog = rfd::AsyncFileDialog::new()
                        .add_filter("JSON", &["json"])
                        .set_file_name("cropmark-settings.json")
                        .set_title(i18n::t("settings.config.export_dialog_title"));
                    let Some(file) = dialog.save_file().await else {
                        return;
                    };
                    let path = file.path().to_path_buf();
                    let result = match crate::settings::export_settings_json(&snapshot)
                        .and_then(|json| std::fs::write(&path, json).map_err(|e| e.to_string()))
                    {
                        Ok(()) => SettingsTransferResult::Exported(path),
                        Err(err) => SettingsTransferResult::Error(err),
                    };
                    if let Ok(mut guard) = slot.lock() {
                        *guard = Some(result);
                    }
                    wake_event_loop(&proxy);
                });
            }
            SettingsCommand::ImportSettings => {
                let slot = Arc::clone(&self.settings_transfer_result);
                let proxy = self.proxy.clone();
                crate::host::spawn(async move {
                    let dialog = rfd::AsyncFileDialog::new()
                        .add_filter("JSON", &["json"])
                        .set_title(i18n::t("settings.config.import_dialog_title"));
                    let Some(file) = dialog.pick_file().await else {
                        return;
                    };
                    let path = file.path().to_path_buf();
                    let result = match std::fs::read_to_string(&path)
                        .map_err(|e| e.to_string())
                        .and_then(|raw| crate::settings::import_settings_json(&raw))
                    {
                        Ok(imported) => SettingsTransferResult::Imported(Box::new(imported)),
                        Err(err) => SettingsTransferResult::Error(err),
                    };
                    if let Ok(mut guard) = slot.lock() {
                        *guard = Some(result);
                    }
                    wake_event_loop(&proxy);
                });
            }
            SettingsCommand::ResetDefaults => {
                let defaults = crate::settings::StoredSettings {
                    onboarding_done: true,
                    chrome_revision: crate::settings::CHROME_REVISION,
                    ..crate::settings::StoredSettings::default()
                };
                self.apply_settings(defaults, true);
                self.show_toast_payload(
                    event_loop,
                    super::toast::ToastPayload::new(
                        i18n::t("settings.config.reset_done"),
                        super::toast::ToastTone::Success,
                    ),
                );
            }
            SettingsCommand::PickExportDirectory => {
                let initial = self
                    .settings
                    .export
                    .existing_directory()
                    .map(std::path::Path::to_path_buf);
                let slot = Arc::clone(&self.picked_export_dir);
                let proxy = self.proxy.clone();
                crate::host::spawn(async move {
                    let mut dialog = rfd::AsyncFileDialog::new()
                        .set_title(i18n::t("settings.export.dir_dialog_title"));
                    if let Some(dir) = initial {
                        dialog = dialog.set_directory(dir);
                    }
                    if let Some(folder) = dialog.pick_folder().await {
                        let chosen = folder.path().to_string_lossy().into_owned();
                        if !chosen.trim().is_empty() {
                            if let Ok(mut guard) = slot.lock() {
                                *guard = Some(chosen);
                            }
                            wake_event_loop(&proxy);
                        }
                    }
                });
            }
            SettingsCommand::PickBeautifyImage => {
                let slot = Arc::clone(&self.picked_beautify_image);
                let proxy = self.proxy.clone();
                crate::host::spawn(async move {
                    let dialog = rfd::AsyncFileDialog::new()
                        .add_filter(
                            i18n::t("dialog.images_filter"),
                            &["png", "jpg", "jpeg", "webp"],
                        )
                        .set_title(i18n::t("dialog.pick_beautify_image_title"));
                    if let Some(file) = dialog.pick_file().await {
                        let chosen = file.path().to_string_lossy().into_owned();
                        if !chosen.trim().is_empty() {
                            if let Ok(mut guard) = slot.lock() {
                                *guard = Some(chosen);
                            }
                            wake_event_loop(&proxy);
                        }
                    }
                });
            }
            SettingsCommand::Open(target) => {
                if let Err(error) = self.open_window(event_loop, target) {
                    log::error!("open {} failed: {error}", target.label());
                }
            }
            SettingsCommand::CheckUpdates => {
                crate::updates::start_check();
                self.sync_update_state(event_loop);
            }
            SettingsCommand::InstallUpdate { version } => {
                crate::updates::start_install(version);
                self.sync_update_state(event_loop);
            }
            SettingsCommand::CancelUpdate => {
                crate::updates::cancel_download();
                self.sync_update_state(event_loop);
            }
            SettingsCommand::OpenReleasePage { url } => {
                if let Err(error) = crate::updates::open_release_page(Some(&url)) {
                    self.show_toast_payload(
                        event_loop,
                        super::toast::ToastPayload::new(error, super::toast::ToastTone::Danger),
                    );
                }
                self.sync_update_state(event_loop);
            }
            SettingsCommand::DismissRelaunchNotice => {
                crate::updates::dismiss_relaunch_notice();
                self.sync_update_state(event_loop);
            }
            SettingsCommand::Quit => event_loop.exit(),
        }
    }

    /// 贴图窗口动作：命令都作用在核心状态与窗口/剪贴板/导出上，执行后把
    /// 最新快照送回各贴图视图。返回 `true` 表示当前窗口已被关闭。
    fn handle_pin_commands(
        &mut self,
        event_loop: &ActiveEventLoop,
        key: WindowKey,
        commands: Vec<PinCommand>,
    ) {
        if !matches!(key, WindowKey::Pin(_)) {
            return;
        }
        let label = key.label().into_owned();
        for command in commands {
            if self.handle_pin_command(event_loop, &label, command) {
                break;
            }
        }
    }

    fn handle_hub_pin_action(
        &mut self,
        event_loop: &ActiveEventLoop,
        action: super::hub::HubPinAction,
    ) {
        use super::hub::HubPinAction;
        match action {
            HubPinAction::Focus(label) => {
                if let Some(key) = WindowKey::from_label(&label) {
                    self.set_pin_window_hidden(key, false);
                    if let Some(renderer) = self.renderers.get(&key) {
                        renderer.window().set_window_level(WindowLevel::AlwaysOnTop);
                        renderer.window().focus_window();
                        renderer.window().request_redraw();
                    }
                    self.sync_hub_pins();
                }
            }
            HubPinAction::ToggleVisibility(label) => {
                if let Some(key) = WindowKey::from_label(&label) {
                    let currently_hidden =
                        self.hidden_pins.contains(&key) || self.pins_user_hidden;
                    self.set_pin_window_hidden(key, !currently_hidden);
                    self.sync_hub_pins();
                    self.refresh_tray_click_through();
                }
            }
            HubPinAction::ExitClickThrough(label) => {
                self.apply_pin_click_through(&label, false);
                self.sync_hub_pins();
            }
            HubPinAction::ExitAllClickThrough => {
                self.handle_menu_command(event_loop, MenuCommand::ExitClickThrough);
                self.sync_hub_pins();
            }
            HubPinAction::ToggleAllVisibility => {
                self.toggle_all_pins_visibility(event_loop);
                self.sync_hub_pins();
            }
            HubPinAction::RestoreLastClosed => {
                self.restore_last_closed_pin(event_loop);
                self.sync_hub_pins();
            }
            HubPinAction::Close(label) => {
                if let Some(key) = WindowKey::from_label(&label) {
                    self.close_pin_window(event_loop, key);
                }
            }
        }
    }

    fn set_pin_window_hidden(&mut self, key: WindowKey, hidden: bool) {
        if let Some(renderer) = self.renderers.get(&key) {
            if hidden {
                self.hidden_pins.insert(key);
                renderer.window().set_visible(false);
                crate::host::set_native_window_visible(key, false);
                self.manager.hidden(key);
                self.repaint_deadlines.remove(&key);
            } else {
                self.hidden_pins.remove(&key);
                self.pins_user_hidden = false;
                renderer.window().set_window_level(WindowLevel::AlwaysOnTop);
                renderer.window().set_visible(true);
                crate::host::set_native_window_visible(key, true);
                self.manager.created(key);
                renderer.window().request_redraw();
            }
        }
    }

    fn handle_pin_command(
        &mut self,
        event_loop: &ActiveEventLoop,
        label: &str,
        command: PinCommand,
    ) -> bool {
        match command {
            PinCommand::Copy => {
                self.start_pin_copy(label);
            }
            PinCommand::CopyFile => {
                self.start_pin_copy_file(label);
            }
            PinCommand::DragOut => {
                self.start_pin_drag_out(event_loop, label);
            }
            PinCommand::Save => {
                self.start_pin_save(label);
            }
            PinCommand::QuickSave => {
                self.start_pin_quick_save(label);
            }
            PinCommand::Ocr => {
                self.begin_pin_ocr(label);
            }
            PinCommand::ToggleColorPicker => {
                if let Some(key) = WindowKey::from_label(label) {
                    if let Some(view) = self.views.get_mut(&key).and_then(WindowView::pin) {
                        view.toggle_color_picker();
                    }
                    self.request_redraw(key);
                }
            }
            PinCommand::CopyColor(text) => match crate::clipboard::copy_text(&text) {
                Ok(()) => {
                    let msg = i18n::tp("toast.color_copied", &[("hex", &text)]);
                    self.pin_note(label, msg.clone(), false);
                    self.show_pin_toast(msg, super::toast::ToastTone::Success);
                }
                Err(_) => {
                    let msg = i18n::t("toast.color_copy_failed");
                    self.pin_note(label, msg.clone(), true);
                    self.show_pin_toast(msg, super::toast::ToastTone::Danger);
                }
            },
            PinCommand::ToggleThumbnail => match crate::pin::native_toggle_thumbnail(label) {
                Ok(pin) => {
                    let collapsed = pin.state.collapsed;
                    self.apply_pin_geometry(&pin);
                    self.refresh_pin_view(label);
                    if !collapsed {
                        self.pin_note(label, i18n::t("pin.note.expanded"), false);
                    }
                }
                Err(error) => self.pin_note(label, error, true),
            },
            PinCommand::RestoreLastClosed => {
                self.restore_last_closed_pin(event_loop);
            }
            PinCommand::OpenExternalMenu { local_pos } => {
                self.open_external_pin_menu(event_loop, label, local_pos);
            }
            PinCommand::Rotate => match crate::pin::native_rotate_pin(label) {
                Ok(pin) => {
                    self.apply_pin_geometry(&pin);
                    self.refresh_pin_frame(label);
                }
                Err(error) => self.pin_note(label, error, true),
            },
            PinCommand::RotateCcw => match crate::pin::native_rotate_pin_ccw(label) {
                Ok(pin) => {
                    self.apply_pin_geometry(&pin);
                    self.refresh_pin_frame(label);
                }
                Err(error) => self.pin_note(label, error, true),
            },
            PinCommand::FlipHorizontal | PinCommand::FlipVertical => {
                let horizontal = matches!(command, PinCommand::FlipHorizontal);
                match crate::pin::native_flip_pin(label, horizontal) {
                    Ok(_) => self.refresh_pin_frame(label),
                    Err(error) => self.pin_note(label, error, true),
                }
            }
            PinCommand::SetOpacity(opacity) => match crate::pin::native_set_opacity(label, opacity)
            {
                Ok(_) => {
                    self.refresh_pin_view(label);
                    self.sync_pin_window_opacity(label);
                }
                Err(error) => self.pin_note(label, error, true),
            },
            PinCommand::SetClickThrough(enabled) => {
                self.apply_pin_click_through(label, enabled);
            }
            PinCommand::ToggleLock => match crate::pin::native_toggle_lock(label) {
                Ok(pin) => {
                    let locked = pin.state.locked;
                    self.apply_pin_geometry(&pin);
                    self.refresh_pin_view(label);
                    self.pin_note(
                        label,
                        i18n::t(if locked {
                            "pin.note.locked"
                        } else {
                            "pin.note.unlocked"
                        }),
                        false,
                    );
                }
                Err(error) => self.pin_note(label, error, true),
            },
            PinCommand::TogglePixelGrid => {
                let current_nearest = WindowKey::from_label(label)
                    .and_then(|key| self.views.get_mut(&key).and_then(WindowView::pin))
                    .is_some_and(|view| view.effective_nearest());
                match crate::pin::native_toggle_pixel_grid(label, current_nearest) {
                    Ok(_) => self.refresh_pin_view(label),
                    Err(error) => self.pin_note(label, error, true),
                }
            }
            PinCommand::Nudge { dx, dy } => {
                let moved = crate::pin::native_nudge_pin(label, f64::from(dx), f64::from(dy));
                if !moved.is_empty() {
                    self.apply_pin_geometry_set(moved);
                }
            }
            PinCommand::GroupAll => match crate::pin::native_group_all_pins() {
                Ok(count) => {
                    self.refresh_all_pin_views();
                    let text = i18n::tp("pin.note.grouped", &[("count", &count.to_string())]);
                    self.pin_note(label, text, false);
                }
                Err(error) => self.pin_note(label, error, true),
            },
            PinCommand::JoinGroup(num) => match crate::pin::native_join_group(label, num) {
                Ok(pin) => {
                    self.refresh_all_pin_views();
                    let text = if pin.state.group_number == Some(num) {
                        i18n::tp("pin.note.joined_group", &[("group", &num.to_string())])
                    } else {
                        i18n::t("pin.note.ungrouped")
                    };
                    self.pin_note(label, text, false);
                }
                Err(error) => self.pin_note(label, error, true),
            },
            PinCommand::ToggleGroupVisibility => {
                let members = crate::pin::native_group_members(label);
                if !members.is_empty() {
                    let any_visible = members.iter().any(|m| {
                        WindowKey::from_label(m)
                            .is_some_and(|k| !self.hidden_pins.contains(&k))
                    });
                    for member in members {
                        if let Some(member_key) = WindowKey::from_label(&member) {
                            self.set_pin_window_hidden(member_key, any_visible);
                        }
                    }
                    self.sync_hub_pins();
                    self.refresh_tray_click_through();
                }
            }
            PinCommand::Ungroup => match crate::pin::native_ungroup_pin(label) {
                Ok(_) => {
                    self.refresh_all_pin_views();
                    self.pin_note(label, i18n::t("pin.note.ungrouped"), false);
                }
                Err(error) => self.pin_note(label, error, true),
            },
            PinCommand::SetTextTheme(theme) => {
                if let Some(pin) = crate::pin::native_pin(label) {
                    match crate::pin::native_set_text_style(label, theme, pin.state.text_size) {
                        Ok(updated) => {
                            self.apply_pin_geometry(&updated);
                            self.refresh_pin_frame(label);
                        }
                        Err(error) => self.pin_note(label, error, true),
                    }
                }
            }
            PinCommand::SetTextSize(size) => {
                if let Some(pin) = crate::pin::native_pin(label) {
                    match crate::pin::native_set_text_style(label, pin.state.text_theme, size) {
                        Ok(updated) => {
                            self.apply_pin_geometry(&updated);
                            self.refresh_pin_frame(label);
                        }
                        Err(error) => self.pin_note(label, error, true),
                    }
                }
            }
            PinCommand::Annotate => self.begin_pin_edit(label),
            PinCommand::ResetZoom => match crate::pin::native_reset_zoom(label) {
                Ok(pins) => self.apply_pin_geometry_set(pins),
                Err(error) => self.pin_note(label, error, true),
            },
            PinCommand::Zoom { zoom_in, anchor } => {
                let anchor = self.pin_zoom_anchor(label, anchor);
                match crate::pin::native_zoom_pin(label, zoom_in, anchor) {
                    Ok(pins) => self.apply_pin_geometry_set(pins),
                    Err(error) => self.pin_note(label, error, true),
                }
            }
            PinCommand::Resize { size } => {
                if let Some(pin) =
                    crate::pin::native_resize_pin(label, (f64::from(size.x), f64::from(size.y)))
                {
                    self.apply_pin_geometry(&pin);
                    self.refresh_pin_view(label);
                }
            }
            PinCommand::Close => {
                if let Some(key) = WindowKey::from_label(label) {
                    self.close_pin_window(event_loop, key);
                }
                return true;
            }
        }
        false
    }

    /// 缩放/旋转可能联动整组：逐个应用几何并同步状态。
    fn apply_pin_geometry_set(&mut self, pins: Vec<crate::pin::NativePin>) {
        for pin in pins {
            let label = pin.label().to_owned();
            self.apply_pin_geometry(&pin);
            self.refresh_pin_view(&label);
        }
    }

    // -----------------------------------------------------------------------
    // 预览/标注编辑器（R4/R6/R11）
    // -----------------------------------------------------------------------

    fn preview_view(&mut self) -> Option<&mut PreviewView> {
        self.views
            .get_mut(&WindowKey::Preview)
            .and_then(WindowView::preview)
    }

    fn preview_note(&mut self, key: &str) {
        if let Some(view) = self.preview_view() {
            view.set_note_key(key);
        }
        self.request_redraw(WindowKey::Preview);
    }

    fn preview_note_params(&mut self, key: &str, params: &[(&str, &str)]) {
        if let Some(view) = self.preview_view() {
            view.set_note_key_params(key, params);
        }
        self.request_redraw(WindowKey::Preview);
    }

    fn preview_error(&mut self, message: impl Into<String>) {
        if let Some(view) = self.preview_view() {
            view.set_error(message);
        }
        self.request_redraw(WindowKey::Preview);
    }

    /// 把当前预览会话灌入视图。同一代际重复唤出只重绘，不重置正在编辑的状态。
    fn seed_preview_view(&mut self, key: WindowKey) {
        if key != WindowKey::Preview {
            return;
        }
        let host = crate::capture::CaptureHost;
        let snapshot: PreviewSnapshot = match session::preview_snapshot(&host) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                // 已有画面时保留（例如抓取开始隐藏了预览又取消）：预览窗口
                // 也保留最后一次内容；只在从未载入过时显示载入失败。
                if let Some(view) = self.preview_view() {
                    if view.is_loaded() {
                        view.set_error(error.user_message());
                    } else {
                        view.set_load_error(error.user_message());
                    }
                }
                self.request_redraw(key);
                return;
            }
        };
        let same_session = self
            .preview_view()
            .is_some_and(|view| view.is_loaded() && view.generation() == snapshot.generation);
        if !same_session {
            self.cancel_preview_ocr_job();
            let input = PreviewInput {
                frame: snapshot.frame.clone(),
                annotations: snapshot.annotations.clone(),
                writeback: snapshot.writeback.clone(),
                mode: snapshot.mode,
                long_capture: snapshot.long_capture_enabled,
                copy_state: snapshot.copy.code(),
                generation: snapshot.generation,
            };
            let copy = snapshot.copy;
            let writeback = snapshot.writeback.is_some();
            let carried = !snapshot.annotations.is_empty();
            if let Some(view) = self.preview_view() {
                view.load(input);
                // 携带说明与复制状态合并成一条提示（旧前端同一提示条语义）。
                let mut notes = Vec::new();
                if carried {
                    notes.push(i18n::t("preview.note.inline_annotations"));
                }
                if writeback {
                    notes.push(i18n::t("preview.copied_writeback"));
                } else {
                    match copy {
                        crate::capture::ui::PreviewCopyState::Copied => {
                            notes.push(i18n::t("preview.copied_clean"))
                        }
                        crate::capture::ui::PreviewCopyState::Failed => {}
                        crate::capture::ui::PreviewCopyState::Disabled
                            if snapshot.mode == crate::hotkeys::CaptureMode::Fullscreen =>
                        {
                            let modifier = if cfg!(target_os = "macos") {
                                "⌘"
                            } else {
                                "Ctrl+"
                            };
                            notes.push(i18n::tp(
                                "preview.note.fullscreen_ready",
                                &[("mod", modifier)],
                            ));
                        }
                        crate::capture::ui::PreviewCopyState::Disabled => {
                            notes.push(i18n::t("preview.copied_disabled"))
                        }
                    }
                }
                if copy == crate::capture::ui::PreviewCopyState::Failed && !writeback {
                    view.set_error(i18n::t("preview.copied_manual_failed"));
                } else if !notes.is_empty() {
                    view.set_note_text(notes.join(" · "), false);
                }
            }
        }
        // 壳上的「取字 / 识别二维码」标记在预览打开后消费一次。
        let start_ocr = session::take_pending_preview_ocr(&host);
        let start_qr = session::take_pending_preview_qr(&host);
        if start_ocr {
            self.start_preview_ocr();
        } else if start_qr {
            self.start_preview_qr();
        }
        self.request_redraw(key);
    }

    fn push_preview_job(
        queue: &Arc<Mutex<Vec<PreviewJobEntry>>>,
        proxy: &EventLoopProxy<NativeEvent>,
        generation: u64,
        job: PreviewJob,
    ) {
        if let Ok(mut guard) = queue.lock() {
            guard.push(PreviewJobEntry { generation, job });
        }
        wake_event_loop(proxy);
    }

    /// 预览命令后台化准备：校验忙碌态、提交进行中的文字草稿并取出会话代际、标注与导出快照。
    fn begin_preview_export_job(
        &mut self,
    ) -> Option<(
        u64,
        Vec<crate::annotate::Annotation>,
        crate::settings::ExportSettings,
    )> {
        let view = self.preview_view()?;
        if view.busy {
            return None;
        }
        view.editor.commit_text();
        let generation = view.generation();
        let annotations = view.editor.export_list();
        let export = view.export.clone();
        view.set_busy(true);
        self.request_redraw(WindowKey::Preview);
        Some((generation, annotations, export))
    }

    fn start_preview_copy(&mut self, close_after: bool) {
        let Some((generation, annotations, export)) = self.begin_preview_export_job() else {
            return;
        };
        let annotated = !annotations.is_empty();
        let queue = self.preview_jobs.clone();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("cropmark-preview-copy".into())
            .spawn(move || {
                let result = session::current_preview_frame_for_generation(
                    &crate::capture::CaptureHost,
                    generation,
                )
                .map_err(|error| error.user_message())
                .and_then(|frame| crate::export::annotated_frame(frame, &annotations))
                .and_then(|rendered| crate::export::compose_output(rendered, &export))
                .and_then(|output| {
                    crate::clipboard::copy_frame(&output).map_err(|error| error.user_message())
                });
                Self::push_preview_job(
                    &queue,
                    &proxy,
                    generation,
                    PreviewJob::Copy {
                        result,
                        annotated,
                        close_after,
                    },
                );
            });
        if spawned.is_err() {
            if let Some(view) = self.preview_view() {
                view.set_busy(false);
            }
            self.preview_error(i18n::t("error.capture.thread_failed"));
        }
    }

    fn start_preview_copy_file(&mut self) {
        let Some((generation, annotations, export)) = self.begin_preview_export_job() else {
            return;
        };
        let mode = session::current_capture_mode(&crate::capture::CaptureHost);
        let queue = self.preview_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let result = match crate::host::spawn_blocking(move || {
                let frame = session::current_preview_frame_for_generation(
                    &crate::capture::CaptureHost,
                    generation,
                )
                .map_err(|error| error.user_message())?;
                let rendered = crate::export::annotated_frame(frame, &annotations)?;
                let path = crate::export_temp::materialize_frame(&rendered, &export, mode, true)?;
                crate::clipboard::copy_file(&path).map_err(|error| error.user_message())
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(()) => Err(i18n::t("error.capture.thread_failed")),
            };
            Self::push_preview_job(&queue, &proxy, generation, PreviewJob::CopyFile(result));
        });
    }

    fn start_preview_quick_save(&mut self) {
        let Some((generation, annotations, export)) = self.begin_preview_export_job() else {
            return;
        };
        let frame = match session::current_preview_frame_for_generation(
            &crate::capture::CaptureHost,
            generation,
        ) {
            Ok(frame) => frame,
            Err(error) => {
                if let Some(view) = self.preview_view() {
                    view.set_busy(false);
                }
                self.preview_error(error.user_message());
                return;
            }
        };
        let mode = session::current_capture_mode(&crate::capture::CaptureHost);
        let queue = self.preview_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let result = match crate::host::spawn_blocking(move || {
                let rendered = crate::export::annotated_frame(frame, &annotations)?;
                let outcome = crate::export::quick_save_frame(rendered, &export, mode, true)?;
                session::mark_preview_file_written_for_generation(
                    &crate::capture::CaptureHost,
                    generation,
                );
                Ok(outcome)
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(()) => Err(i18n::t("error.capture.thread_failed")),
            };
            Self::push_preview_job(&queue, &proxy, generation, PreviewJob::QuickSave(result));
        });
    }

    fn start_preview_drag_out(&mut self, event_loop: &ActiveEventLoop) {
        let Some((generation, annotations, export)) = self.begin_preview_export_job() else {
            return;
        };
        let mode = session::current_capture_mode(&crate::capture::CaptureHost);
        let materialized = session::current_preview_frame_for_generation(
            &crate::capture::CaptureHost,
            generation,
        )
        .map_err(|error| error.user_message())
        .and_then(|frame| crate::export::annotated_frame(frame, &annotations))
        .and_then(|rendered| crate::export_temp::materialize_frame(&rendered, &export, mode, true));
        if let Some(view) = self.preview_view() {
            view.set_busy(false);
        }
        match materialized {
            Ok(path) => self.run_native_drag_out(event_loop, WindowKey::Preview, path),
            Err(error) => self.preview_error(error),
        }
    }

    fn run_native_drag_out(
        &mut self,
        event_loop: &ActiveEventLoop,
        source_key: WindowKey,
        path: std::path::PathBuf,
    ) {
        let Some(renderer) = self.renderers.get(&source_key) else {
            return;
        };
        match crate::platform::dnd::start_file_drag(renderer.window(), &[path]) {
            Ok(crate::platform::dnd::DragOutOutcome::Completed { .. }) => {}
            Ok(crate::platform::dnd::DragOutOutcome::Unsupported) => {
                self.show_toast_payload(
                    event_loop,
                    super::toast::ToastPayload::new(
                        i18n::t("toast.drag_out_unsupported"),
                        super::toast::ToastTone::Warning,
                    ),
                );
            }
            Err(error) => {
                self.show_toast_payload(
                    event_loop,
                    super::toast::ToastPayload::new(error, super::toast::ToastTone::Danger),
                );
            }
        }
    }

    fn start_preview_save(&mut self) {
        let Some((generation, annotations, export)) = self.begin_preview_export_job() else {
            return;
        };
        // 在异步弹出文件对话框前立即锁定当前帧快照：
        // 1) 对话框打开期间若触发新截图替换预览会话，确认保存仍将旧帧与旧标注配对落盘，不跨会话混拼；
        // 2) 对话框打开期间若关闭预览窗，确认保存仍可将已锁定快照完整写入磁盘并给出 Toast 反馈。
        let frame = match session::current_preview_frame_for_generation(
            &crate::capture::CaptureHost,
            generation,
        ) {
            Ok(frame) => frame,
            Err(error) => {
                if let Some(view) = self.preview_view() {
                    view.set_busy(false);
                }
                self.preview_error(error.user_message());
                return;
            }
        };
        let capture_mode = session::current_capture_mode(&crate::capture::CaptureHost);
        let queue = self.preview_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let fallback = export.last_format;
            let mut dialog = rfd::AsyncFileDialog::new()
                .add_filter(
                    i18n::t("dialog.images_filter"),
                    &["png", "jpg", "jpeg", "webp"],
                )
                .set_file_name(crate::export::suggested_file_name(
                    &export,
                    capture_mode,
                    crate::export::FileNaming::Preview,
                    fallback.extension(),
                ))
                .set_title(i18n::t("dialog.save_capture_title"));
            if let Some(directory) = export.existing_directory() {
                dialog = dialog.set_directory(directory);
            }
            let result = if let Some(file) = dialog.save_file().await {
                let target = file.path().to_path_buf();
                let quality = export.quality;
                match crate::host::spawn_blocking(move || {
                    let rendered = crate::export::annotated_frame(frame, &annotations)?;
                    let output = crate::export::compose_output(rendered, &export)?;
                    let (path, format) = crate::export::resolve_target(target, fallback);
                    write_preview_export(&path, &output, format, export.quality.value())?;
                    session::mark_preview_file_written_for_generation(
                        &crate::capture::CaptureHost,
                        generation,
                    );
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| {
                            crate::export::default_capture_file_name(format.extension())
                        });
                    let last_dir = path
                        .parent()
                        .map(|parent| parent.to_string_lossy().into_owned());
                    Ok(Some(PreviewSaveOutcome {
                        name,
                        path,
                        format,
                        quality,
                        last_dir,
                    }))
                })
                .await
                {
                    Ok(outcome) => outcome,
                    Err(()) => Err(i18n::t("error.capture.thread_failed")),
                }
            } else {
                Ok(None)
            };
            Self::push_preview_job(&queue, &proxy, generation, PreviewJob::Save(result));
        });
    }

    fn start_preview_pin(&mut self, event_loop: &ActiveEventLoop) {
        let target = self.resolve_pin_cursor_target(event_loop);
        let cursor = target.cursor;
        let work = target.work;
        let physical_scale = target.physical_scale;
        let Some((generation, annotations, export)) = self.begin_preview_export_job() else {
            return;
        };
        let queue = self.preview_jobs.clone();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("cropmark-preview-pin".into())
            .spawn(move || {
                let result = session::current_preview_frame_for_generation(
                    &crate::capture::CaptureHost,
                    generation,
                )
                .map_err(|error| error.user_message())
                .and_then(|frame| crate::export::compose_pin_frame(frame, &annotations, &export))
                .and_then(|rendered| crate::pin::native_open_pin(rendered, None, cursor, work));
                Self::push_preview_job(
                    &queue,
                    &proxy,
                    generation,
                    PreviewJob::Pin {
                        result,
                        physical_scale,
                    },
                );
            });
        if spawned.is_err() {
            if let Some(view) = self.preview_view() {
                view.set_busy(false);
            }
            self.preview_error(i18n::t("error.capture.thread_failed"));
        }
    }

    fn start_preview_update_pin(&mut self) {
        let Some(label) = session::writeback_target(&crate::capture::CaptureHost) else {
            self.preview_error(i18n::t("error.pin.not_editing"));
            return;
        };
        let Some((generation, annotations, export)) = self.begin_preview_export_job() else {
            return;
        };
        let queue = self.preview_jobs.clone();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("cropmark-preview-update-pin".into())
            .spawn(move || {
                let result = session::current_preview_frame_for_generation(
                    &crate::capture::CaptureHost,
                    generation,
                )
                .map_err(|error| error.user_message())
                .and_then(|frame| crate::export::compose_pin_frame(frame, &annotations, &export))
                .and_then(|rendered| {
                    crate::pin::native_replace_content(&label, rendered).map(|_| ())
                });
                Self::push_preview_job(
                    &queue,
                    &proxy,
                    generation,
                    PreviewJob::UpdatePin { label, result },
                );
            });
        if spawned.is_err() {
            if let Some(view) = self.preview_view() {
                view.set_busy(false);
            }
            self.preview_error(i18n::t("error.capture.thread_failed"));
        }
    }

    fn start_preview_transform(&mut self, kind: PreviewTransformKind) {
        let Some(view) = self.preview_view() else {
            return;
        };
        // 一次只跑一个预览重活：忙时忽略重复点击/快捷键。
        if view.busy {
            return;
        }
        // 变换会重映射整份图元列表；先提交进行中的文字，避免草稿随结果丢失。
        view.editor.commit_text();
        let generation = view.generation();
        let annotations = view.editor.annotations();
        view.set_busy(true);
        view.set_note_key("preview.note.transforming");
        self.request_redraw(WindowKey::Preview);
        // 坐标映射以变换前的帧尺寸为准（变换后宽高可能互换）；只读宽高，
        // 不在 UI 线程复制整幅像素。
        let size = session::preview_frame_size(&crate::capture::CaptureHost).unwrap_or((1, 1));
        let (direction, note_key) = match kind {
            PreviewTransformKind::RotateLeft => (
                TransformDirection::Apply(FrameTransform::RotateCcw {
                    width: f64::from(size.0),
                }),
                "preview.note.rotated_left",
            ),
            PreviewTransformKind::RotateRight => (
                TransformDirection::Apply(FrameTransform::RotateCw {
                    height: f64::from(size.1),
                }),
                "preview.note.rotated_right",
            ),
            PreviewTransformKind::Crop { x, y, .. } => (
                TransformDirection::Apply(FrameTransform::Crop {
                    dx: -f64::from(x),
                    dy: -f64::from(y),
                }),
                "preview.note.cropped",
            ),
            PreviewTransformKind::Undo => (TransformDirection::Undo, "preview.note.transform_undone"),
            PreviewTransformKind::Redo => (TransformDirection::Redo, "preview.note.transform_redone"),
        };
        let queue = self.preview_jobs.clone();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("cropmark-preview-transform".into())
            .spawn(move || {
                let result = match kind {
                    PreviewTransformKind::RotateLeft => {
                        pollster::block_on(session::rotate_preview(
                            RotationDirection::Left,
                            annotations,
                        ))
                    }
                    PreviewTransformKind::RotateRight => {
                        pollster::block_on(session::rotate_preview(
                            RotationDirection::Right,
                            annotations,
                        ))
                    }
                    PreviewTransformKind::Crop { x, y, width, height } => {
                        pollster::block_on(session::crop_preview(
                            x,
                            y,
                            width,
                            height,
                            annotations,
                        ))
                    }
                    PreviewTransformKind::Undo => {
                        pollster::block_on(session::undo_preview_transform())
                    }
                    PreviewTransformKind::Redo => {
                        pollster::block_on(session::redo_preview_transform())
                    }
                }
                .map_err(|error| error.user_message());
                Self::push_preview_job(
                    &queue,
                    &proxy,
                    generation,
                    PreviewJob::Transform {
                        result,
                        direction,
                        note_key,
                    },
                );
            });
        if spawned.is_err() {
            if let Some(view) = self.preview_view() {
                view.set_busy(false);
            }
            self.preview_error(i18n::t("error.capture.thread_failed"));
        }
    }

    fn cancel_preview_ocr_job(&mut self) {
        self.ocr_job_id = self.ocr_job_id.wrapping_add(1);
        if let Some(flag) = self.ocr_cancel.take() {
            flag.store(true, Ordering::Release);
        }
    }

    fn start_preview_ocr(&mut self) {
        self.cancel_history_ocr_indexer();
        let Some(view) = self.preview_view() else {
            return;
        };
        if view.busy {
            return;
        }
        let generation = view.generation();
        view.show_ocr();
        view.ocr.start();
        view.set_busy(true);
        self.request_redraw(WindowKey::Preview);
        self.cancel_preview_ocr_job();
        let job_id = self.ocr_job_id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.ocr_cancel = Some(Arc::clone(&cancel));
        let queue = self.preview_jobs.clone();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("cropmark-preview-ocr".into())
            .spawn(move || {
                let result = match session::current_preview_frame_for_generation(
                    &crate::capture::CaptureHost,
                    generation,
                ) {
                    Ok(frame) => {
                        let stage_queue = queue.clone();
                        let stage_proxy = proxy.clone();
                        let mut on_stage = |stage: crate::ocr::OcrStage| {
                            Self::push_preview_job(
                                &stage_queue,
                                &stage_proxy,
                                generation,
                                PreviewJob::OcrStage { job_id, stage },
                            );
                        };
                        super::ocr::recognize_with_progress(&frame, &mut on_stage, &cancel)
                    }
                    Err(_) => Err(crate::ocr::OcrError::NoPreview),
                };
                Self::push_preview_job(
                    &queue,
                    &proxy,
                    generation,
                    PreviewJob::Ocr { job_id, result },
                );
            });
        if spawned.is_err() {
            self.cancel_preview_ocr_job();
            let message = i18n::t("error.capture.thread_failed");
            if let Some(view) = self.preview_view() {
                view.set_busy(false);
                view.ocr.fail(message.clone());
            }
            self.preview_error(message);
        }
    }

    fn start_preview_qr(&mut self) {
        let Some(view) = self.preview_view() else {
            return;
        };
        if view.busy {
            return;
        }
        let generation = view.generation();
        view.show_qr();
        view.qr.start();
        view.set_busy(true);
        self.request_redraw(WindowKey::Preview);
        let queue = self.preview_jobs.clone();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("cropmark-preview-qr".into())
            .spawn(move || {
                let result = session::current_preview_frame_for_generation(
                    &crate::capture::CaptureHost,
                    generation,
                )
                .map_err(|error| error.user_message())
                .and_then(|frame| super::qr::recognize(&frame));
                Self::push_preview_job(&queue, &proxy, generation, PreviewJob::Qr(result));
            });
        if spawned.is_err() {
            let message = i18n::t("error.capture.thread_failed");
            if let Some(view) = self.preview_view() {
                view.set_busy(false);
                view.qr.fail(message.clone());
            }
            self.preview_error(message);
        }
    }

    /// 取回后台预览任务结果并落到视图。
    ///
    /// 按 `entry.generation` 严格匹配当前 `PreviewView::generation()`：
    /// - 窗口已关闭或已切换为新截图会话时，绝不向新会话回写状态或误清 `busy`；
    /// - 离线保存任务在关窗/换会话后完成时，仍记住导出偏好并通过 Toast 提示结果；
    /// - 定向只重绘 Preview 窗口。
    fn poll_preview_jobs(&mut self, event_loop: &ActiveEventLoop) {
        let jobs = self
            .preview_jobs
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        if jobs.is_empty() {
            return;
        }
        let mut redraw_preview = false;
        for entry in jobs {
            let matches_current = preview_job_matches_view(
                self.renderers.contains_key(&WindowKey::Preview),
                self.preview_view().map(|view| view.generation()),
                entry.generation,
            );
            if !matches_current {
                match entry.job {
                    PreviewJob::Save(result) => match result {
                        Ok(Some(PreviewSaveOutcome {
                            name,
                            path,
                            format,
                            quality,
                            last_dir,
                        })) => {
                            let mut next = self.settings.clone();
                            next.export.last_format = format;
                            next.export.last_dir = last_dir;
                            next.export.quality = quality;
                            self.apply_settings(next, true);
                            crate::capture::ui::show_saved_toast(
                                &crate::capture::CaptureHost,
                                &name,
                                path,
                            );
                        }
                        Ok(None) => {}
                        Err(message) => {
                            crate::capture::ui::show_toast_with_tone(
                                &crate::capture::CaptureHost,
                                &message,
                                super::toast::ToastTone::Danger,
                            );
                        }
                    },
                    PreviewJob::QuickSave(Ok(outcome)) => {
                        crate::capture::ui::show_saved_toast(
                            &crate::capture::CaptureHost,
                            &outcome.name,
                            outcome.path,
                        );
                    }
                    PreviewJob::QuickSave(Err(message)) => {
                        crate::capture::ui::show_toast_with_tone(
                            &crate::capture::CaptureHost,
                            &message,
                            super::toast::ToastTone::Danger,
                        );
                    }
                    PreviewJob::CopyFile(Ok(())) => {
                        crate::capture::ui::show_toast_key(
                            &crate::capture::CaptureHost,
                            "toast.copied_file",
                        );
                    }
                    PreviewJob::CopyFile(Err(message)) => {
                        crate::capture::ui::show_toast_with_tone(
                            &crate::capture::CaptureHost,
                            &message,
                            super::toast::ToastTone::Danger,
                        );
                    }
                    _ => {}
                }
                continue;
            }
            redraw_preview = true;
            match entry.job {
                PreviewJob::Transform {
                    result,
                    direction,
                    note_key,
                } => match result {
                    Ok(outcome) => {
                        if let Some(view) = self.preview_view() {
                            view.apply_transform(outcome, direction, note_key);
                        }
                        if let Ok(frame) = session::current_preview_frame_for_generation(
                            &crate::capture::CaptureHost,
                            entry.generation,
                        ) {
                            if let Some(view) = self.preview_view() {
                                view.set_frame_pixels(frame);
                            }
                        }
                    }
                    Err(message) => {
                        if let Some(view) = self.preview_view() {
                            view.set_busy(false);
                            view.set_error(message);
                        }
                    }
                },
                PreviewJob::OcrStage { job_id, stage } => {
                    if job_id != self.ocr_job_id {
                        continue;
                    }
                    if let Some(view) = self.preview_view() {
                        view.ocr.set_stage(stage);
                    }
                }
                PreviewJob::Ocr { job_id, result } => {
                    if job_id != self.ocr_job_id {
                        continue;
                    }
                    self.ocr_cancel = None;
                    match result {
                        Err(crate::ocr::OcrError::Cancelled) => {
                            if let Some(view) = self.preview_view() {
                                view.ocr.cancel();
                                view.set_busy(false);
                            }
                        }
                        other => {
                            if let Some(view) = self.preview_view() {
                                view.apply_ocr(other.map_err(|error| error.user_message()));
                            }
                        }
                    }
                }
                PreviewJob::Qr(result) => {
                    if let Some(view) = self.preview_view() {
                        view.apply_qr(result);
                    }
                }
                PreviewJob::Copy {
                    result,
                    annotated,
                    close_after,
                } => {
                    if let Some(view) = self.preview_view() {
                        view.set_busy(false);
                    }
                    match result {
                        Ok(()) => {
                            if close_after {
                                let toast_key = if annotated {
                                    "preview.copied_annotated"
                                } else {
                                    "toast.copied"
                                };
                                crate::capture::ui::show_toast_with_tone(
                                    &crate::capture::CaptureHost,
                                    &i18n::t(toast_key),
                                    super::toast::ToastTone::Success,
                                );
                                self.close_window(event_loop, WindowKey::Preview);
                                redraw_preview = false;
                            } else if annotated {
                                self.preview_note("preview.copied_annotated");
                            } else {
                                self.preview_note("preview.copied_clean");
                            }
                        }
                        Err(message) => self.preview_error(message),
                    }
                }
                PreviewJob::CopyFile(result) => {
                    if let Some(view) = self.preview_view() {
                        view.set_busy(false);
                    }
                    match result {
                        Ok(()) => {
                            self.preview_note("preview.note.copied_file");
                            crate::capture::ui::show_toast_key(
                                &crate::capture::CaptureHost,
                                "toast.copied_file",
                            );
                        }
                        Err(message) => self.preview_error(message),
                    }
                }
                PreviewJob::QuickSave(result) => {
                    if let Some(view) = self.preview_view() {
                        view.set_busy(false);
                    }
                    match result {
                        Ok(outcome) => {
                            self.preview_note_params(
                                "preview.note.saved",
                                &[("name", &outcome.name)],
                            );
                            crate::capture::ui::show_saved_toast(
                                &crate::capture::CaptureHost,
                                &outcome.name,
                                outcome.path,
                            );
                        }
                        Err(message) => {
                            self.preview_error(message.clone());
                            crate::capture::ui::show_toast_with_tone(
                                &crate::capture::CaptureHost,
                                &message,
                                super::toast::ToastTone::Danger,
                            );
                        }
                    }
                }
                PreviewJob::Save(result) => {
                    if let Some(view) = self.preview_view() {
                        view.set_busy(false);
                    }
                    match result {
                        Ok(Some(PreviewSaveOutcome {
                            name,
                            path,
                            format,
                            quality,
                            last_dir,
                        })) => {
                            let mut next = self.settings.clone();
                            next.export.last_format = format;
                            next.export.last_dir = last_dir;
                            next.export.quality = quality;
                            self.apply_settings(next, true);
                            self.preview_note_params("preview.note.saved", &[("name", &name)]);
                            crate::capture::ui::show_saved_toast(
                                &crate::capture::CaptureHost,
                                &name,
                                path,
                            );
                        }
                        Ok(None) => self.preview_note("preview.note.save_canceled"),
                        Err(message) => self.preview_error(message),
                    }
                }
                PreviewJob::Pin {
                    result,
                    physical_scale,
                } => {
                    if let Some(view) = self.preview_view() {
                        view.set_busy(false);
                    }
                    match result {
                        Ok(pin) => match self.open_pin_window_with_scale(
                            event_loop,
                            pin,
                            physical_scale,
                        ) {
                            Ok(()) => self.preview_note("preview.note.pinned"),
                            Err(error) => self.preview_error(error.to_string()),
                        },
                        Err(message) => self.preview_error(message),
                    }
                }
                PreviewJob::UpdatePin { label, result } => {
                    if let Some(view) = self.preview_view() {
                        view.set_busy(false);
                    }
                    match result {
                        Ok(()) => {
                            // R5: 写回标注后完整保留用户原有的透明度与缩放比例，不再重置 1:1 缩放。
                            if let Some(pin) = crate::pin::native_pin(&label) {
                                self.apply_pin_geometry(&pin);
                            }
                            self.refresh_pin_frame(&label);
                            self.sync_pin_window_opacity(&label);
                            self.close_window(event_loop, WindowKey::Preview);
                            redraw_preview = false;
                        }
                        Err(message) => self.preview_error(message),
                    }
                }
                PreviewJob::PickBeautifyImage(picked) => {
                    if let Some(path) = picked {
                        if let Some(view) = self.preview_view() {
                            view.set_beautify_image_path(path);
                        }
                    }
                }
            }
        }
        if redraw_preview && self.renderers.contains_key(&WindowKey::Preview) {
            self.request_redraw(WindowKey::Preview);
        }
    }

    fn handle_preview_commands(
        &mut self,
        event_loop: &ActiveEventLoop,
        commands: Vec<PreviewCommand>,
    ) {
        for command in commands {
            if self.handle_preview_command(event_loop, command) {
                break;
            }
        }
        self.request_redraw(WindowKey::Preview);
    }

    /// 返回 `true` 表示预览窗口已关闭，后续命令不再执行。
    fn handle_preview_command(
        &mut self,
        event_loop: &ActiveEventLoop,
        command: PreviewCommand,
    ) -> bool {
        match command {
            PreviewCommand::Close => {
                self.close_window(event_loop, WindowKey::Preview);
                true
            }
            PreviewCommand::Copy => {
                self.start_preview_copy(false);
                false
            }
            PreviewCommand::CopyAndClose => {
                self.start_preview_copy(true);
                false
            }
            PreviewCommand::CopyFile => {
                self.start_preview_copy_file();
                false
            }
            PreviewCommand::DragOut => {
                self.start_preview_drag_out(event_loop);
                false
            }
            PreviewCommand::Save => {
                self.start_preview_save();
                false
            }
            PreviewCommand::QuickSave => {
                self.start_preview_quick_save();
                false
            }
            PreviewCommand::Pin => {
                self.start_preview_pin(event_loop);
                false
            }
            PreviewCommand::UpdatePin => {
                self.start_preview_update_pin();
                false
            }
            PreviewCommand::CaptureAgain => {
                match session::capture_again_long() {
                    Ok(()) => {}
                    Err(message) => self.preview_error(message),
                }
                false
            }
            PreviewCommand::RotateLeft => {
                self.start_preview_transform(PreviewTransformKind::RotateLeft);
                false
            }
            PreviewCommand::RotateRight => {
                self.start_preview_transform(PreviewTransformKind::RotateRight);
                false
            }
            PreviewCommand::Crop { x, y, width, height } => {
                self.start_preview_transform(PreviewTransformKind::Crop {
                    x,
                    y,
                    width,
                    height,
                });
                false
            }
            PreviewCommand::UndoTransform => {
                self.start_preview_transform(PreviewTransformKind::Undo);
                false
            }
            PreviewCommand::RedoTransform => {
                self.start_preview_transform(PreviewTransformKind::Redo);
                false
            }
            PreviewCommand::RecognizeOcr => {
                self.start_preview_ocr();
                false
            }
            PreviewCommand::CancelOcr => {
                self.cancel_preview_ocr_job();
                if let Some(view) = self.preview_view() {
                    view.ocr.cancel();
                    view.set_busy(false);
                }
                false
            }
            PreviewCommand::RecognizeQr => {
                self.start_preview_qr();
                false
            }
            PreviewCommand::CopyOcrAll => {
                let text = self.preview_view().and_then(|view| view.ocr.all_text());
                match text {
                    Some(text) => match crate::clipboard::copy_text(&text) {
                        Ok(()) => self.preview_note("preview.note.ocr_all_copied"),
                        Err(error) => self.preview_error(error.user_message()),
                    },
                    None => self.preview_error(crate::ocr::OcrError::NoText.user_message()),
                }
                false
            }
            PreviewCommand::CopyOcrSelected => {
                let text = self.preview_view().and_then(|view| view.ocr.selected_text());
                match text {
                    Some(text) => match crate::clipboard::copy_text(&text) {
                        Ok(()) => self.preview_note("preview.note.ocr_copied"),
                        Err(error) => self.preview_error(error.user_message()),
                    },
                    None => self.preview_error(crate::ocr::OcrError::NoSelection.user_message()),
                }
                false
            }
            PreviewCommand::CopyOcrFragment(fragment) => {
                let full = self
                    .preview_view()
                    .map(|view| view.ocr.full_text())
                    .unwrap_or_default();
                let normalized = full.replace("\r\n", "\n").replace('\r', "\n");
                let trimmed = fragment.trim();
                if trimmed.is_empty() || !normalized.contains(trimmed) {
                    self.preview_error(crate::ocr::OcrError::NoSelection.user_message());
                } else {
                    match crate::clipboard::copy_text(trimmed) {
                        Ok(()) => self.preview_note("preview.note.ocr_fragment_copied"),
                        Err(error) => self.preview_error(error.user_message()),
                    }
                }
                false
            }
            PreviewCommand::CopyQr(text) => {
                let known = self.preview_view().is_some_and(|view| {
                    let contents: Vec<String> =
                        view.qr.codes.iter().map(|code| code.text.clone()).collect();
                    crate::qr::is_accepted_copy(&contents, &text)
                });
                if !known {
                    self.preview_error(crate::qr::QrError::NoResult.user_message());
                } else {
                    match crate::qr::copy_content(super::qr::runtime(), &text) {
                        Ok(_) => self.preview_note("preview.note.qr_copied"),
                        Err(message) => self.preview_error(message),
                    }
                }
                false
            }
            PreviewCommand::OpenQrUrl(url) => {
                let known = self
                    .preview_view()
                    .is_some_and(|view| view.qr.codes.iter().any(|code| code.text.trim() == url.trim()));
                if !known {
                    self.preview_error(crate::qr::QrError::NoResult.user_message());
                } else {
                    match crate::system::opener::open_url(&url) {
                        Ok(()) => self.preview_note("preview.note.qr_opened"),
                        Err(message) => self.preview_error(message),
                    }
                }
                false
            }
            PreviewCommand::CopyText { text, note_key } => {
                match crate::clipboard::copy_text(&text) {
                    Ok(()) => self.preview_note(note_key),
                    Err(error) => self.preview_error(error.user_message()),
                }
                false
            }
            PreviewCommand::SaveAnnotationDefaults(defaults) => {
                let sanitized = defaults.sanitized();
                if self.settings.annotation_defaults != sanitized {
                    let mut next = self.settings.clone();
                    next.annotation_defaults = sanitized;
                    self.apply_settings(next, true);
                }
                false
            }
            PreviewCommand::SetQuality(quality) => {
                let mut next = self.settings.clone();
                next.export.quality = quality;
                self.apply_settings(next, true);
                false
            }
            PreviewCommand::SetBeautify(enabled) => {
                let mut next = self.settings.clone();
                next.export.apply_beautify = enabled;
                self.apply_settings(next, true);
                false
            }
            PreviewCommand::SetBeautifyPreset(preset) => {
                let mut next = self.settings.clone();
                next.export.beautify.preset = preset;
                self.apply_settings(next, true);
                false
            }
            PreviewCommand::SetBeautifyOptions(options) => {
                let mut next = self.settings.clone();
                next.export.beautify = options.sanitized();
                self.apply_settings(next, true);
                if let Some(view) = self.preview_view() {
                    view.take_beautify_options_dirty();
                }
                false
            }
            PreviewCommand::SaveBeautifyDefaults {
                apply_beautify,
                options,
            } => {
                let mut next = self.settings.clone();
                next.export.apply_beautify = apply_beautify;
                next.export.beautify = options.sanitized();
                self.apply_settings(next, true);
                if let Some(view) = self.preview_view() {
                    view.take_beautify_options_dirty();
                }
                false
            }
            PreviewCommand::PickBeautifyImage => {
                let generation = self.preview_view().map_or(0, |view| view.generation());
                let queue = self.preview_jobs.clone();
                let proxy = self.proxy.clone();
                crate::host::spawn(async move {
                    let dialog = rfd::AsyncFileDialog::new()
                        .add_filter(
                            i18n::t("dialog.images_filter"),
                            &["png", "jpg", "jpeg", "webp"],
                        )
                        .set_title(i18n::t("dialog.pick_beautify_image_title"));
                    let picked = dialog
                        .pick_file()
                        .await
                        .map(|file| file.path().to_string_lossy().into_owned())
                        .filter(|p| !p.trim().is_empty());
                    Self::push_preview_job(
                        &queue,
                        &proxy,
                        generation,
                        PreviewJob::PickBeautifyImage(picked),
                    );
                });
                false
            }
            PreviewCommand::Reload => {
                self.cancel_preview_ocr_job();
                if let Some(view) = self.preview_view() {
                    view.invalidate_session();
                }
                self.seed_preview_view(WindowKey::Preview);
                false
            }
        }
    }

    fn push_pin_job(
        queue: &Arc<Mutex<Vec<PinJob>>>,
        proxy: &EventLoopProxy<NativeEvent>,
        job: PinJob,
    ) {
        if let Ok(mut guard) = queue.lock() {
            guard.push(job);
        }
        wake_event_loop(proxy);
    }

    /// 贴图后台线程异步复制（R5）：PNG 编码与剪贴板写入不再阻塞 UI 主线程。
    fn start_pin_copy(&mut self, label: &str) {
        let label_owned = label.to_owned();
        let text = crate::pin::native_text(label);
        let frame = if text.is_none() {
            match crate::pin::native_frame(label) {
                Ok(frame) => Some(frame),
                Err(error) => {
                    self.pin_note(label, error, true);
                    return;
                }
            }
        } else {
            None
        };
        let queue = self.pin_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let result = match crate::host::spawn_blocking(move || {
                if let Some(text) = text {
                    crate::clipboard::copy_text(&text)
                        .map(|()| i18n::t("pin.note.copied_text"))
                        .map_err(|error| error.user_message())
                } else if let Some(frame) = frame {
                    let png = crate::capture::buffer::encode_png(&frame)
                        .map_err(|error| error.user_message())?;
                    crate::clipboard::copy_frame_with_png(&frame, &png)
                        .map_err(|error| error.user_message())?;
                    Ok(i18n::t("pin.note.copied"))
                } else {
                    Err(i18n::t("error.pin.source_gone"))
                }
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(()) => Err(i18n::t("error.capture.thread_failed")),
            };
            Self::push_pin_job(
                &queue,
                &proxy,
                PinJob::Copy {
                    label: label_owned,
                    result,
                },
            );
        });
    }

    fn start_pin_copy_file(&mut self, label: &str) {
        let frame = match crate::pin::native_frame(label) {
            Ok(frame) => frame,
            Err(error) => {
                self.pin_note(label, error, true);
                return;
            }
        };
        let label_owned = label.to_owned();
        let export = self.settings.export.clone();
        let queue = self.pin_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let result = match crate::host::spawn_blocking(move || {
                let path = crate::export_temp::materialize_frame(&frame, &export, None, false)?;
                crate::clipboard::copy_file(&path).map_err(|error| error.user_message())?;
                Ok(i18n::t("toast.copied_file"))
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(()) => Err(i18n::t("error.capture.thread_failed")),
            };
            Self::push_pin_job(
                &queue,
                &proxy,
                PinJob::Copy {
                    label: label_owned,
                    result,
                },
            );
        });
    }

    fn start_pin_quick_save(&mut self, label: &str) {
        let frame = match crate::pin::native_frame(label) {
            Ok(frame) => frame,
            Err(error) => {
                self.pin_note(label, error, true);
                return;
            }
        };
        let label_owned = label.to_owned();
        let export = self.settings.export.clone();
        let queue = self.pin_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let result = match crate::host::spawn_blocking(move || {
                let outcome = crate::export::quick_save_frame(frame, &export, None, false)?;
                let last_dir = outcome
                    .path
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned());
                Ok(Some(PinSaveOutcome {
                    name: outcome.name,
                    path: outcome.path,
                    format: outcome.format,
                    last_dir,
                }))
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(()) => Err(i18n::t("error.capture.thread_failed")),
            };
            Self::push_pin_job(
                &queue,
                &proxy,
                PinJob::Save {
                    label: label_owned,
                    result,
                },
            );
        });
    }

    fn start_pin_drag_out(&mut self, event_loop: &ActiveEventLoop, label: &str) {
        let Some(source_key) = WindowKey::from_label(label) else {
            return;
        };
        let frame = match crate::pin::native_frame(label) {
            Ok(frame) => frame,
            Err(error) => {
                self.pin_note(label, error, true);
                return;
            }
        };
        match crate::export_temp::materialize_frame(&frame, &self.settings.export, None, false) {
            Ok(path) => self.run_native_drag_out(event_loop, source_key, path),
            Err(error) => self.pin_note(label, error, true),
        }
    }

    /// 贴图异步保存（R4/R5）：遵循全局导出设置（默认目录、格式、质量与文件名模板），
    /// 使用 `rfd::AsyncFileDialog` + `spawn_blocking` 编码写盘，不阻塞 UI 交互。
    fn start_pin_save(&mut self, label: &str) {
        let frame = match crate::pin::native_frame(label) {
            Ok(frame) => frame,
            Err(error) => {
                self.pin_note(label, error, true);
                return;
            }
        };
        let label_owned = label.to_owned();
        let export = self.settings.export.clone();
        let queue = self.pin_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let fallback = export.last_format;
            let default_name = if export.use_filename_template {
                crate::export::suggested_file_name(
                    &export,
                    None,
                    crate::export::FileNaming::Preview,
                    fallback.extension(),
                )
            } else {
                format!(
                    "Cropmark_pin_{}.{}",
                    crate::filename_template::local_stamp(),
                    fallback.extension()
                )
            };
            let mut dialog = rfd::AsyncFileDialog::new()
                .add_filter(
                    i18n::t("dialog.images_filter"),
                    &["png", "jpg", "jpeg", "webp"],
                )
                .set_file_name(default_name)
                .set_title(i18n::t("dialog.save_pin_title"));
            if let Some(directory) = export.existing_directory() {
                dialog = dialog.set_directory(directory);
            }
            let result = if let Some(file) = dialog.save_file().await {
                let target = file.path().to_path_buf();
                let quality = export.quality.value();
                match crate::host::spawn_blocking(move || {
                    let (resolved, format) = crate::export::resolve_target(target, fallback);
                    crate::export::write_export(&resolved, &frame, format, quality)?;
                    let name = resolved
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| i18n::t("pin.save_default_name"));
                    let last_dir = resolved
                        .parent()
                        .map(|parent| parent.to_string_lossy().into_owned());
                    Ok(Some(PinSaveOutcome {
                        name,
                        path: resolved,
                        format,
                        last_dir,
                    }))
                })
                .await
                {
                    Ok(outcome) => outcome,
                    Err(()) => Err(i18n::t("error.capture.thread_failed")),
                }
            } else {
                Ok(None)
            };
            Self::push_pin_job(
                &queue,
                &proxy,
                PinJob::Save {
                    label: label_owned,
                    result,
                },
            );
        });
    }

    /// 取回贴图异步复制、保存与拖入文件贴图结果：更新导出记忆、发射带 `RevealFile` 的 Toast 与贴图内提示。
    fn poll_pin_jobs(&mut self, event_loop: &ActiveEventLoop) {
        let jobs = self
            .pin_jobs
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        for job in jobs {
            match job {
                PinJob::Copy { label, result } => {
                    self.finish_pin_note(&label, result);
                }
                PinJob::Save { label, result } => match result {
                    Ok(Some(PinSaveOutcome {
                        name,
                        path,
                        format,
                        last_dir,
                    })) => {
                        let mut next = self.settings.clone();
                        let mut changed = false;
                        if let Some(dir) = last_dir {
                            if next.export.last_dir.as_deref() != Some(dir.as_str()) {
                                next.export.last_dir = Some(dir);
                                changed = true;
                            }
                        }
                        if next.export.last_format != format {
                            next.export.last_format = format;
                            changed = true;
                        }
                        if changed {
                            self.apply_settings(next, true);
                        }
                        crate::capture::ui::show_saved_toast(
                            &crate::capture::CaptureHost,
                            &name,
                            path,
                        );
                        self.pin_note(&label, i18n::tp("pin.note.saved", &[("name", &name)]), false);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        self.pin_note(&label, error.clone(), true);
                        self.show_pin_toast(error, super::toast::ToastTone::Danger);
                    }
                },
                PinJob::DroppedFile {
                    result,
                    physical_scale,
                } => match result {
                    Ok((pin, downsampled)) => {
                        if let Err(error) =
                            self.open_pin_window_with_scale(event_loop, pin, physical_scale)
                        {
                            log::error!("dropped image pin window failed: {error}");
                            self.show_pin_toast(
                                i18n::tp(
                                    "error.pin.window_create",
                                    &[("error", &error.to_string())],
                                ),
                                super::toast::ToastTone::Danger,
                            );
                        } else if downsampled {
                            self.show_pin_toast(
                                i18n::tp(
                                    "clipboard.hint.downsampled",
                                    &[(
                                        "side",
                                        &crate::clipboard::read::MAX_IMAGE_FILE_SIDE.to_string(),
                                    )],
                                ),
                                super::toast::ToastTone::Info,
                            );
                        }
                    }
                    Err(error) => {
                        self.show_pin_toast(error, super::toast::ToastTone::Warning);
                    }
                },
            }
        }
    }

    /// 贴图离线 OCR（R4）：提取当前贴图变换后帧，保留原贴图并直接打开离线 OCR 检视器。
    fn begin_pin_ocr(&mut self, label: &str) {
        let frame = match crate::pin::native_frame(label) {
            Ok(frame) => frame,
            Err(error) => {
                self.pin_note(label, error, true);
                return;
            }
        };
        if let Err(error) =
            crate::capture::open_pin_ocr_preview(&crate::capture::CaptureHost, frame)
        {
            self.pin_note(label, error.user_message(), true);
        }
    }

    /// 小贴图右键/更多唤出独立浮层菜单 `WindowKey::PinMenu`（锚定点击点并钳制到屏幕工作区）。
    fn open_external_pin_menu(
        &mut self,
        event_loop: &ActiveEventLoop,
        label: &str,
        local_pos: egui::Pos2,
    ) {
        let Some(pin) = crate::pin::native_pin(label) else {
            return;
        };
        let color_picker_active = WindowKey::from_label(label)
            .and_then(|key| self.views.get_mut(&key).and_then(WindowView::pin))
            .is_some_and(|view| view.color_picker_active);
        let anchor = (
            pin.position.0 + f64::from(local_pos.x),
            pin.position.1 + f64::from(local_pos.y),
        );
        let menu_size = (f64::from(super::pin::EXTERNAL_MENU_WIDTH), 460.0);
        let position = match self.pin_work_area(event_loop) {
            Some(work) => clamp_menu_origin(anchor, menu_size, work),
            None => anchor,
        };
        self.pin_placements.insert(
            WindowKey::PinMenu,
            PinPlacement {
                position,
                size: menu_size,
                physical_scale: None,
            },
        );
        self.pin_menu_target = Some(label.to_owned());
        self.pin_menu_focused = false;
        let open_result = if self.renderers.contains_key(&WindowKey::PinMenu) {
            if let Some(renderer) = self.renderers.get(&WindowKey::PinMenu) {
                renderer
                    .window()
                    .set_outer_position(LogicalPosition::new(position.0, position.1));
            }
            self.reveal_window(event_loop, WindowKey::PinMenu);
            Ok(())
        } else {
            self.open_window(event_loop, WindowKey::PinMenu)
        };
        if let Err(error) = open_result {
            log::warn!("open external pin menu failed: {error}");
            return;
        }
        let options =
            crate::pin::native_options(&self.settings.pin, crate::context::tray_available());
        let count = crate::pin::native_pin_count();
        let has_closed = crate::pin::has_closed_pins();
        if let Some(menu) = self
            .views
            .get_mut(&WindowKey::PinMenu)
            .and_then(WindowView::pin_menu)
        {
            menu.load(
                label.to_owned(),
                pin.state,
                options,
                count,
                color_picker_active,
                has_closed,
            );
        }
        self.request_redraw(WindowKey::PinMenu);
    }

    /// 恢复最近关闭的贴图（R4）：从 `CLOSED_PINS` 栈顶重建贴图窗口，满员时给清晰提示不覆盖已有贴图。
    fn restore_last_closed_pin(&mut self, event_loop: &ActiveEventLoop) {
        let areas = self.monitor_areas(event_loop);
        match crate::pin::native_restore_last_closed_pin(&areas) {
            Ok(pin) => match self.open_pin_window(event_loop, pin) {
                Ok(()) => {
                    self.show_pin_toast(
                        i18n::t("pin.note.restored"),
                        super::toast::ToastTone::Success,
                    );
                }
                Err(error) => {
                    log::error!("restore closed pin window failed: {error}");
                    self.show_pin_toast(
                        i18n::tp("error.pin.window_create", &[("error", &error.to_string())]),
                        super::toast::ToastTone::Danger,
                    );
                }
            },
            Err(message) => {
                self.show_pin_toast(message, super::toast::ToastTone::Warning);
            }
        }
        self.refresh_all_pin_views();
        self.refresh_tray_click_through();
    }

    fn effective_pins_hidden(&self) -> bool {
        effective_pins_hidden(
            self.pins_user_hidden,
            self.renderers.keys().copied(),
            &self.hidden_pins,
            &self.capture_hidden_pins,
        )
    }

    /// 一键隐藏/显示全部贴图（R4）：仅切换用户可见态，与截屏前自动隐藏 `capture_hidden_pins` 严格分离，
    /// 保留 `STORE` 与持久化记录。
    fn toggle_all_pins_visibility(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderers.contains_key(&WindowKey::PinMenu) {
            self.close_window(event_loop, WindowKey::PinMenu);
        }
        if crate::pin::native_pin_count() == 0 {
            self.pins_user_hidden = false;
            self.refresh_tray_click_through();
            return;
        }
        let currently_hidden = self.effective_pins_hidden();
        let (next_hidden, targets) = plan_toggle_all_pins(
            currently_hidden,
            self.renderers.keys().copied(),
            &self.capture_hidden_pins,
        );
        self.pins_user_hidden = next_hidden;
        for key in targets {
            if let Some(renderer) = self.renderers.get(&key) {
                if next_hidden {
                    self.hidden_pins.insert(key);
                    renderer.window().set_visible(false);
                    crate::host::set_native_window_visible(key, false);
                    self.manager.hidden(key);
                    self.repaint_deadlines.remove(&key);
                } else {
                    self.hidden_pins.remove(&key);
                    renderer.window().set_window_level(WindowLevel::AlwaysOnTop);
                    renderer.window().set_visible(true);
                    crate::host::set_native_window_visible(key, true);
                    self.manager.created(key);
                    renderer.window().request_redraw();
                }
            }
        }
        self.sync_hub_pins();
        self.show_pin_toast(
            i18n::t(if next_hidden {
                "pin.note.all_hidden"
            } else {
                "pin.note.all_shown"
            }),
            super::toast::ToastTone::Info,
        );
        self.refresh_tray_click_through();
    }

    fn apply_pin_click_through(&mut self, label: &str, enabled: bool) {
        if enabled && !window_effects::click_through_supported() {
            self.pin_note(label, i18n::t("pin.click_through.unsupported"), true);
            return;
        }
        if enabled && !crate::context::tray_available() {
            self.pin_note(label, i18n::t("pin.click_through.no_tray"), true);
            return;
        }
        let Some(key) = WindowKey::from_label(label) else {
            return;
        };
        let Some(renderer) = self.renderers.get(&key) else {
            return;
        };
        match window_effects::set_click_through(renderer.window(), enabled) {
            Ok(()) => match crate::pin::native_set_click_through(label, enabled) {
                Ok(_) => {
                    self.refresh_pin_view(label);
                    let note = i18n::t(if enabled {
                        "pin.note.click_through_on"
                    } else {
                        "pin.note.click_through_off"
                    });
                    self.pin_note(label, note, false);
                    self.refresh_tray_click_through();
                }
                Err(error) => self.pin_note(label, error, true),
            },
            Err(error) => self.pin_note(label, error.0, true),
        }
    }

    /// 再标注：把当前显示内容装入预览会话并标记回写目标；打开期间来源贴图
    /// 取消置顶，预览关闭/取消后由 `finish_native_pin_edit` 恢复。
    fn begin_pin_edit(&mut self, label: &str) {
        let frame = match crate::pin::native_frame(label) {
            Ok(frame) => frame,
            Err(error) => {
                self.pin_note(label, error, true);
                return;
            }
        };
        let Some(key) = WindowKey::from_label(label) else {
            return;
        };
        if let Some(previous) =
            crate::capture::session::writeback_target(&crate::capture::CaptureHost)
        {
            if previous != label {
                if let Some(previous_key) = WindowKey::from_label(&previous) {
                    if let Some(renderer) = self.renderers.get(&previous_key) {
                        renderer.window().set_window_level(WindowLevel::AlwaysOnTop);
                    }
                }
            }
        }
        if let Some(renderer) = self.renderers.get(&key) {
            renderer.window().set_window_level(WindowLevel::Normal);
        }
        if let Err(error) = crate::capture::open_pin_edit_preview(
            &crate::capture::CaptureHost,
            frame,
            label.to_owned(),
        ) {
            if let Some(renderer) = self.renderers.get(&key) {
                renderer.window().set_window_level(WindowLevel::AlwaysOnTop);
            }
            self.pin_note(label, error.user_message(), true);
        }
    }

    /// 托盘贴图相关状态（穿透/恢复刚关闭/隐藏全部）变化后刷新菜单项。
    fn refresh_tray_click_through(&mut self) {
        let previous = menu::state();
        let mut state = MenuState::from_settings(&self.settings);
        state.monitors = previous.monitors;
        let recording_active =
            crate::capture::session::recording_active(&crate::capture::CaptureHost);
        self.record_active = recording_active;
        state.recording_active = recording_active;
        state.click_through = crate::pin::has_click_through();
        state.has_closed_pins = crate::pin::has_closed_pins();
        state.pin_count = crate::pin::native_pin_count();
        state.pins_hidden = self.effective_pins_hidden();
        state.known_update = self.known_update.clone();
        state.recent_captures = self.recent_captures.clone();
        menu::set_state(state.clone());
        let outcome = self.tray.as_ref().map(|tray| tray.refresh(&state));
        if let Some(Err(error)) = outcome {
            self.report_tray_unavailable(error);
        }
    }

    fn push_history_job(
        jobs: &Arc<Mutex<Vec<HistoryJob>>>,
        proxy: &EventLoopProxy<NativeEvent>,
        job: HistoryJob,
    ) {
        if let Ok(mut queue) = jobs.lock() {
            queue.push(job);
        }
        wake_event_loop(proxy);
    }

    fn poll_settings_jobs(&mut self) {
        let picked = self
            .picked_export_dir
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(dir) = picked {
            let mut next = self.settings.clone();
            next.export.last_dir = Some(dir);
            self.apply_settings(next, true);
        }
        let picked_bg = self
            .picked_beautify_image
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(path) = picked_bg {
            let mut next = self.settings.clone();
            let (blur, fit) = match &next.export.beautify.background_mode {
                crate::beautify::BeautifyBackgroundMode::Image { blur, fit, .. } => (*blur, *fit),
                _ => (0.0, crate::beautify::BackgroundImageFit::Cover),
            };
            next.export.beautify.background_mode =
                crate::beautify::BeautifyBackgroundMode::Image { path, blur, fit };
            next.export.apply_beautify = true;
            self.apply_settings(next, true);
        }
        let save_outcome = self
            .settings_save_result
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some((seq, result)) = save_outcome {
            if seq == self.settings_save_seq.load(Ordering::Acquire) {
                match result {
                    Ok(()) => {
                        if let Some(view) = self.settings_view_mut() {
                            view.set_saved();
                        }
                    }
                    Err(error) => {
                        log::warn!("save settings failed: {error}");
                        if let Some(view) = self.settings_view_mut() {
                            view.set_error(i18n::tp(
                                "notice.persist_failed",
                                &[("applied", &i18n::t("settings.saved")), ("error", &error)],
                            ));
                        }
                    }
                }
                self.request_redraw(WindowKey::Settings);
                self.request_redraw(WindowKey::Hub);
            }
        }
        let transfer = self
            .settings_transfer_result
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(transfer) = transfer {
            match transfer {
                SettingsTransferResult::Exported(path) => {
                    if let Some(view) = self.settings_view_mut() {
                        view.set_saved();
                    }
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "cropmark-settings.json".to_string());
                    crate::capture::ui::show_saved_toast(
                        &crate::capture::CaptureHost,
                        &name,
                        path,
                    );
                }
                SettingsTransferResult::Imported(mut imported) => {
                    imported.onboarding_done = true;
                    self.apply_settings(*imported, true);
                    crate::capture::ui::show_toast_with_tone(
                        &crate::capture::CaptureHost,
                        &i18n::t("settings.config.import_done"),
                        super::toast::ToastTone::Success,
                    );
                }
                SettingsTransferResult::Error(message) => {
                    if let Some(view) = self.settings_view_mut() {
                        view.set_error(message.clone());
                    }
                    crate::capture::ui::show_toast_with_tone(
                        &crate::capture::CaptureHost,
                        &message,
                        super::toast::ToastTone::Danger,
                    );
                }
            }
            self.redraw_settings_host();
        }
    }

    /// 取回历史后台任务结果并定向重绘主中心/历史窗口。
    fn poll_history_jobs(&mut self, event_loop: &ActiveEventLoop) {
        let mut redraw = self.history_wake_pending.swap(false, Ordering::AcqRel);
        let jobs = self
            .history_jobs
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default();
        for job in jobs {
            redraw = true;
            match job {
                HistoryJob::StatusKey(key) => self.set_history_status(key),
                HistoryJob::Saved {
                    text,
                    format,
                    quality,
                    last_dir,
                } => {
                    let mut next = self.settings.clone();
                    next.export.last_format = format;
                    next.export.quality = quality;
                    if let Some(dir) = last_dir {
                        next.export.last_dir = Some(dir);
                    }
                    if next != self.settings {
                        self.apply_settings(next, true);
                    }
                    self.set_history_status_text(text);
                }
                HistoryJob::Error(message) => self.set_history_error(message),
                HistoryJob::Payload {
                    seq,
                    payload,
                    status_key,
                } => {
                    self.update_history_pending_deadline(payload.pending_undo.as_ref());
                    if should_apply_history_payload(self.last_history_payload_seq, seq) {
                        self.last_history_payload_seq = seq;
                        if let Some(view) = self.history_view_mut() {
                            view.apply_payload(*payload);
                        }
                    }
                    if let Some(key) = status_key {
                        self.set_history_status(key);
                    }
                    self.refresh_history_summary_async();
                }
                HistoryJob::Toast {
                    message,
                    tone,
                    action,
                    reload,
                } => {
                    let payload = match action {
                        Some(act) => super::toast::ToastPayload::with_action(
                            message.clone(),
                            tone,
                            act,
                        ),
                        None => super::toast::ToastPayload::new(message.clone(), tone),
                    };
                    self.show_toast_payload(event_loop, payload);
                    self.set_history_status_text(message);
                    if reload {
                        if let Some(view) = self.history_view_mut() {
                            view.request_reload();
                        }
                    }
                    self.refresh_history_summary_async();
                }
                HistoryJob::OcrRebuildPrepared { generation, result } => match result {
                    Ok(count) => {
                        if self.history_ocr_indexer.on_rebuild_prepared(
                            generation,
                            true,
                            Instant::now(),
                            Duration::from_millis(200),
                        ) {
                            let message = i18n::tp(
                                "history.ocr_index_rebuild_started",
                                &[("count", &count.to_string())],
                            );
                            self.show_toast_payload(
                                event_loop,
                                super::toast::ToastPayload::new(
                                    message.clone(),
                                    super::toast::ToastTone::Info,
                                ),
                            );
                            self.set_history_status_text(message);
                            if let Some(view) = self.history_view_mut() {
                                view.request_reload();
                            }
                            self.refresh_history_summary_async();
                        }
                    }
                    Err(error) => {
                        if self.history_ocr_indexer.on_rebuild_prepared(
                            generation,
                            false,
                            Instant::now(),
                            Duration::ZERO,
                        ) || generation == self.history_ocr_indexer.generation
                        {
                            self.set_history_error(error);
                        }
                    }
                },
                HistoryJob::OpenPin {
                    result,
                    physical_scale,
                } => match result {
                    Ok(pin) => {
                        if let Err(error) =
                            self.open_pin_window_with_scale(event_loop, pin, physical_scale)
                        {
                            log::error!("history pin window failed: {error}");
                            self.set_history_error(i18n::tp(
                                "error.pin.window_create",
                                &[("error", &error.to_string())],
                            ));
                        }
                    }
                    Err(error) => self.set_history_error(error),
                },
                HistoryJob::OpenPreview(result) => match result {
                    Ok(()) => {
                        if let Err(error) = self.open_window(event_loop, WindowKey::Preview) {
                            self.set_history_error(error.to_string());
                        }
                    }
                    Err(error) => self.set_history_error(error),
                },
            }
        }
        if redraw {
            self.redraw_history_host();
        }
    }

    /// 按 FIFO 顺序将历史写命令入队，仅在队列空闲时按需启动单条后台排空任务，
    /// 既保持零常驻线程又确保磁盘写入与 `HistoryJob::Payload` 序号严格单调递增。
    fn enqueue_history_write(&self, task: HistoryWriteTask) {
        let should_spawn = {
            let mut guard = self
                .history_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.pending.push_back(task);
            if guard.running {
                false
            } else {
                guard.running = true;
                true
            }
        };
        if !should_spawn {
            return;
        }
        let writes = self.history_writes.clone();
        let jobs = self.history_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let writes_for_worker = writes.clone();
            let jobs_for_worker = jobs.clone();
            let proxy_for_worker = proxy.clone();
            let outcome = crate::host::spawn_blocking(move || {
                drain_history_write_queue(
                    &writes_for_worker,
                    |job| Self::push_history_job(&jobs_for_worker, &proxy_for_worker, job),
                );
            })
            .await;
            if outcome.is_err() {
                if let Ok(mut guard) = writes.lock() {
                    guard.running = false;
                    guard.pending.clear();
                }
                Self::push_history_job(
                    &jobs,
                    &proxy,
                    HistoryJob::Error(i18n::t("error.capture.thread_failed")),
                );
            }
        });
    }

    /// 历史窗口动作：全部全图解码、编码、文件保存弹窗与磁盘变更均迁入后台线程，
    /// 完成后通过 `HistoryJob` 定向唤醒主中心/历史窗，不阻塞主 UI 渲染与交互。
    fn handle_history_commands(
        &mut self,
        event_loop: &ActiveEventLoop,
        commands: Vec<HistoryCommand>,
    ) {
        let Some(context) = crate::context::get() else {
            log::warn!("history command skipped: app context is not installed");
            return;
        };
        let dir = context.paths.history_dir();
        let target = self.resolve_pin_cursor_target(event_loop);
        let cursor = target.cursor;
        let work = target.work;
        let physical_scale = target.physical_scale;
        let export_settings = self.settings.export.clone();
        for command in commands {
            let dir = dir.clone();
            let jobs = self.history_jobs.clone();
            let proxy = self.proxy.clone();
            match command {
                HistoryCommand::Copy { id } => {
                    crate::host::spawn(async move {
                        let job = match crate::host::spawn_blocking(move || {
                            let (_, png) = crate::history::read_entry(&dir, &id)?;
                            let frame = crate::capture::buffer::decode_png(&png)
                                .map_err(|error| error.user_message())?;
                            crate::clipboard::copy_frame_with_png(&frame, &png)
                                .map_err(|error| error.user_message())
                        })
                        .await
                        {
                            Ok(Ok(())) => HistoryJob::StatusKey("history.copied"),
                            Ok(Err(error)) => HistoryJob::Error(error),
                            Err(()) => HistoryJob::Error(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, job);
                    });
                }
                HistoryCommand::CopyFile { id } => {
                    let export = export_settings.clone();
                    let entry_mode = self.history_view_mode(&id);
                    crate::host::spawn(async move {
                        let job = match crate::host::spawn_blocking(move || {
                            let frame = crate::history::load_entry_frame(&dir, &id)?;
                            let path = crate::export_temp::materialize_frame(
                                &frame,
                                &export,
                                entry_mode,
                                true,
                            )?;
                            crate::clipboard::copy_file(&path)
                                .map_err(|error| error.user_message())
                        })
                        .await
                        {
                            Ok(Ok(())) => HistoryJob::StatusKey("toast.copied_file"),
                            Ok(Err(error)) => HistoryJob::Error(error),
                            Err(()) => HistoryJob::Error(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, job);
                    });
                }
                HistoryCommand::DragOut { id } => {
                    let entry_mode = self.history_view_mode(&id);
                    let source_key = if self.renderers.contains_key(&WindowKey::Hub) {
                        WindowKey::Hub
                    } else {
                        WindowKey::History
                    };
                    match crate::history::load_entry_frame(&dir, &id).and_then(|frame| {
                        crate::export_temp::materialize_frame(
                            &frame,
                            &export_settings,
                            entry_mode,
                            true,
                        )
                    }) {
                        Ok(path) => self.run_native_drag_out(event_loop, source_key, path),
                        Err(error) => {
                            self.show_toast_payload(
                                event_loop,
                                super::toast::ToastPayload::new(
                                    error,
                                    super::toast::ToastTone::Danger,
                                ),
                            );
                        }
                    }
                }
                HistoryCommand::QuickSave { id } => {
                    let export = export_settings.clone();
                    let entry_mode = self.history_view_mode(&id);
                    crate::host::spawn(async move {
                        let job = match crate::host::spawn_blocking(move || {
                            let frame = crate::history::load_entry_frame(&dir, &id)?;
                            let outcome = crate::export::quick_save_frame(
                                frame,
                                &export,
                                entry_mode,
                                true,
                            )?;
                            crate::capture::ui::show_saved_toast(
                                &crate::capture::CaptureHost,
                                &outcome.name,
                                outcome.path,
                            );
                            Ok::<HistoryJob, String>(HistoryJob::StatusKey("toast.quick_saved"))
                        })
                        .await
                        {
                            Ok(Ok(job)) => job,
                            Ok(Err(error)) => HistoryJob::Error(error),
                            Err(()) => HistoryJob::Error(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, job);
                    });
                }
                HistoryCommand::Save { id } => {
                    let export = export_settings.clone();
                    let entry_mode = self.history_view_mode(&id);
                    crate::host::spawn(async move {
                        let fallback = export.last_format;
                        let name = crate::export::suggested_file_name(
                            &export,
                            entry_mode,
                            crate::export::FileNaming::Preview,
                            fallback.extension(),
                        );
                        let mut dialog = rfd::AsyncFileDialog::new()
                            .add_filter(
                                i18n::t("dialog.images_filter"),
                                &["png", "jpg", "jpeg", "webp"],
                            )
                            .set_file_name(name)
                            .set_title(i18n::t("dialog.save_capture_title"));
                        if let Some(directory) = export.existing_directory() {
                            dialog = dialog.set_directory(directory);
                        }
                        let Some(file) = dialog.save_file().await else {
                            return;
                        };
                        let target = file.path().to_path_buf();
                        let quality = export.quality;
                        let job = match crate::host::spawn_blocking(move || {
                            let frame = crate::history::load_entry_frame(&dir, &id)?;
                            let output = crate::export::compose_output(frame, &export)?;
                            let (path, format) = crate::export::resolve_target(target, fallback);
                            crate::export::write_export(&path, &output, format, quality.value())?;
                            let name = path
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_else(|| {
                                    crate::export::default_capture_file_name(format.extension())
                                });
                            let last_dir = path
                                .parent()
                                .map(|parent| parent.to_string_lossy().into_owned());
                            crate::capture::ui::show_saved_toast(
                                &crate::capture::CaptureHost,
                                &name,
                                path,
                            );
                            Ok::<HistoryJob, String>(HistoryJob::Saved {
                                text: i18n::tp("toast.saved", &[("name", &name)]),
                                format,
                                quality,
                                last_dir,
                            })
                        })
                        .await
                        {
                            Ok(Ok(saved)) => saved,
                            Ok(Err(error)) => HistoryJob::Error(error),
                            Err(()) => HistoryJob::Error(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, job);
                    });
                }
                HistoryCommand::OpenFile { id } => {
                    crate::host::spawn(async move {
                        let job = match crate::host::spawn_blocking(move || {
                            let path = crate::history::entry_file_path(&dir, &id)?;
                            crate::system::opener::open_path(&path)
                        })
                        .await
                        {
                            Ok(Ok(())) => return,
                            Ok(Err(error)) => HistoryJob::Error(error),
                            Err(()) => HistoryJob::Error(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, job);
                    });
                }
                HistoryCommand::RevealFile { id } => {
                    crate::host::spawn(async move {
                        let job = match crate::host::spawn_blocking(move || {
                            let path = crate::history::entry_file_path(&dir, &id)?;
                            crate::system::opener::reveal_file(&path)
                        })
                        .await
                        {
                            Ok(Ok(())) => return,
                            Ok(Err(error)) => HistoryJob::Error(error),
                            Err(()) => HistoryJob::Error(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, job);
                    });
                }
                HistoryCommand::Pin { id } => {
                    crate::host::spawn(async move {
                        let result = match crate::host::spawn_blocking(move || {
                            let (entry, png) = crate::history::read_entry(&dir, &id)?;
                            crate::pin::native_open_png(png, entry.scale, cursor, work)
                        })
                        .await
                        {
                            Ok(outcome) => outcome,
                            Err(()) => Err(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(
                            &jobs,
                            &proxy,
                            HistoryJob::OpenPin {
                                result,
                                physical_scale,
                            },
                        );
                    });
                }
                HistoryCommand::PinBatch { ids } => {
                    let available =
                        crate::pin::PIN_MAX.saturating_sub(crate::pin::native_pin_count());
                    if available == 0 {
                        self.set_history_error(i18n::t("error.pin.limit_reached"));
                        continue;
                    }
                    let total = ids.len();
                    let take_ids: Vec<String> = ids.into_iter().take(available).collect();
                    let capped = total > take_ids.len();
                    crate::host::spawn(async move {
                        let outcome = crate::host::spawn_blocking(move || {
                            let mut pins = Vec::with_capacity(take_ids.len());
                            let mut first_error: Option<String> = None;
                            for (idx, id) in take_ids.into_iter().enumerate() {
                                let Ok((entry, png)) = crate::history::read_entry(&dir, &id) else {
                                    continue;
                                };
                                let offset = (idx as f64) * 24.0;
                                let shifted = cursor.map(|(x, y)| (x + offset, y + offset));
                                match crate::pin::native_open_png(png, entry.scale, shifted, work) {
                                    Ok(pin) => pins.push(pin),
                                    Err(err) => {
                                        first_error = Some(err);
                                        break;
                                    }
                                }
                            }
                            (pins, first_error)
                        })
                        .await;
                        match outcome {
                            Ok((pins, first_error)) => {
                                let opened_count = pins.len();
                                for pin in pins {
                                    Self::push_history_job(
                                        &jobs,
                                        &proxy,
                                        HistoryJob::OpenPin {
                                            result: Ok(pin),
                                            physical_scale,
                                        },
                                    );
                                }
                                if let Some(error) = first_error {
                                    Self::push_history_job(&jobs, &proxy, HistoryJob::Error(error));
                                } else if capped {
                                    Self::push_history_job(
                                        &jobs,
                                        &proxy,
                                        HistoryJob::Toast {
                                            message: i18n::tp(
                                                "history.batch.pin_capped",
                                                &[
                                                    ("pinned", &opened_count.to_string()),
                                                    ("total", &total.to_string()),
                                                    ("max", &crate::pin::PIN_MAX.to_string()),
                                                ],
                                            ),
                                            tone: super::toast::ToastTone::Warning,
                                            action: None,
                                            reload: false,
                                        },
                                    );
                                }
                            }
                            Err(()) => {
                                Self::push_history_job(
                                    &jobs,
                                    &proxy,
                                    HistoryJob::Error(i18n::t("error.capture.thread_failed")),
                                );
                            }
                        }
                    });
                }
                HistoryCommand::ExportBatch { ids } => {
                    let export = export_settings.clone();
                    crate::host::spawn(async move {
                        let mut dialog = rfd::AsyncFileDialog::new()
                            .set_title(i18n::t("history.batch.export_dialog_title"));
                        if let Some(directory) = export.existing_directory() {
                            dialog = dialog.set_directory(directory);
                        }
                        let Some(folder) = dialog.pick_folder().await else {
                            return;
                        };
                        let target_dir = folder.path().to_path_buf();
                        let target_for_action = target_dir.clone();
                        let job = match crate::host::spawn_blocking(move || {
                            crate::history::batch_export_entries(&dir, &ids, &target_dir, &export)
                        })
                        .await
                        {
                            Ok(Ok(count)) => HistoryJob::Toast {
                                message: i18n::tp(
                                    "history.batch.exported",
                                    &[("count", &count.to_string())],
                                ),
                                tone: super::toast::ToastTone::Success,
                                action: Some(super::toast::ToastAction::RevealFile(
                                    target_for_action,
                                )),
                                reload: false,
                            },
                            Ok(Err(error)) => HistoryJob::Error(error),
                            Err(()) => HistoryJob::Error(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, job);
                    });
                }
                HistoryCommand::CleanupOrphans => {
                    self.run_history_cleanup_orphans();
                }
                HistoryCommand::RebuildOcrIndex => {
                    self.run_history_rebuild_ocr_index();
                }
                HistoryCommand::ClearOcrIndex => {
                    self.run_history_clear_ocr_index();
                }
                HistoryCommand::Reedit { id } => {
                    crate::host::spawn(async move {
                        let result = match crate::host::spawn_blocking(move || {
                            let frame = crate::history::load_entry_frame(&dir, &id)?;
                            crate::capture::session::adopt_history_frame(
                                &crate::capture::CaptureHost,
                                frame,
                            )
                            .map_err(|error| error.user_message())?;
                            Ok(())
                        })
                        .await
                        {
                            Ok(outcome) => outcome,
                            Err(()) => Err(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, HistoryJob::OpenPreview(result));
                    });
                }
                HistoryCommand::Ocr { id } => {
                    crate::host::spawn(async move {
                        let result = match crate::host::spawn_blocking(move || {
                            let frame = crate::history::load_entry_frame(&dir, &id)?;
                            crate::capture::session::adopt_history_frame_with(
                                &crate::capture::CaptureHost,
                                frame,
                                true,
                                false,
                            )
                            .map_err(|error| error.user_message())?;
                            Ok(())
                        })
                        .await
                        {
                            Ok(outcome) => outcome,
                            Err(()) => Err(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, HistoryJob::OpenPreview(result));
                    });
                }
                HistoryCommand::Qr { id } => {
                    crate::host::spawn(async move {
                        let result = match crate::host::spawn_blocking(move || {
                            let frame = crate::history::load_entry_frame(&dir, &id)?;
                            crate::capture::session::adopt_history_frame_with(
                                &crate::capture::CaptureHost,
                                frame,
                                false,
                                true,
                            )
                            .map_err(|error| error.user_message())?;
                            Ok(())
                        })
                        .await
                        {
                            Ok(outcome) => outcome,
                            Err(()) => Err(i18n::t("error.capture.thread_failed")),
                        };
                        Self::push_history_job(&jobs, &proxy, HistoryJob::OpenPreview(result));
                    });
                }
                HistoryCommand::SetFavorite { id, favorite } => {
                    self.enqueue_history_write(HistoryWriteTask {
                        dir,
                        action: HistoryWriteAction::SetFavorite { id, favorite },
                    });
                }
                HistoryCommand::SetFavoriteBatch { ids, favorite } => {
                    self.enqueue_history_write(HistoryWriteTask {
                        dir,
                        action: HistoryWriteAction::SetFavoriteBatch { ids, favorite },
                    });
                }
                HistoryCommand::SetNote { id, note } => {
                    self.enqueue_history_write(HistoryWriteTask {
                        dir,
                        action: HistoryWriteAction::SetNote { id, note },
                    });
                }
                HistoryCommand::Delete { id } => {
                    self.enqueue_history_write(HistoryWriteTask {
                        dir,
                        action: HistoryWriteAction::Delete { id },
                    });
                }
                HistoryCommand::DeleteBatch { ids } => {
                    self.enqueue_history_write(HistoryWriteTask {
                        dir,
                        action: HistoryWriteAction::DeleteBatch { ids },
                    });
                }
                HistoryCommand::Clear => {
                    self.enqueue_history_write(HistoryWriteTask {
                        dir,
                        action: HistoryWriteAction::Clear,
                    });
                }
                HistoryCommand::Undo => {
                    self.enqueue_history_write(HistoryWriteTask {
                        dir,
                        action: HistoryWriteAction::Undo,
                    });
                }
            }
        }
        self.redraw_history_host();
    }

    fn history_view_mode(&mut self, id: &str) -> Option<crate::hotkeys::CaptureMode> {
        let mode = self.history_view_mut().and_then(|view| {
            view.entries
                .iter()
                .find(|entry| entry.id == id)
                .and_then(|entry| entry.mode.clone())
        })?;
        match mode.as_str() {
            "region" => Some(crate::hotkeys::CaptureMode::Region),
            "window" => Some(crate::hotkeys::CaptureMode::Window),
            "fullscreen" => Some(crate::hotkeys::CaptureMode::Fullscreen),
            "long" => Some(crate::hotkeys::CaptureMode::LongCapture),
            _ => None,
        }
    }

    fn set_history_status(&mut self, key: &str) {
        if let Some(view) = self.history_view_mut() {
            view.set_status_key(key);
        }
    }

    fn set_history_error(&mut self, message: String) {
        if let Some(view) = self.history_view_mut() {
            view.set_error(message);
        }
    }

    fn set_history_status_text(&mut self, text: String) {
        if let Some(view) = self.history_view_mut() {
            view.set_status_text(text, false);
        }
    }

    fn run_history_cleanup_orphans(&self) {
        let Some(context) = crate::context::get() else {
            return;
        };
        let dir = context.paths.history_dir();
        let jobs = self.history_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let job = match crate::host::spawn_blocking(move || {
                crate::history::cleanup_orphans(&dir)
            })
            .await
            {
                Ok(Ok((0, _))) => HistoryJob::Toast {
                    message: i18n::t("history.cleanup_orphans_none"),
                    tone: super::toast::ToastTone::Info,
                    action: None,
                    reload: false,
                },
                Ok(Ok((count, bytes))) => HistoryJob::Toast {
                    message: i18n::tp(
                        "history.cleanup_orphans_done",
                        &[
                            ("count", &count.to_string()),
                            ("size", &crate::updates::format_bytes(bytes)),
                        ],
                    ),
                    tone: super::toast::ToastTone::Success,
                    action: None,
                    reload: true,
                },
                Ok(Err(error)) => HistoryJob::Error(error),
                Err(()) => HistoryJob::Error(i18n::t("error.capture.thread_failed")),
            };
            Self::push_history_job(&jobs, &proxy, job);
        });
    }

    fn run_history_rebuild_ocr_index(&mut self) {
        let Some(context) = crate::context::get() else {
            return;
        };
        let generation = self.history_ocr_indexer.begin_manual_rebuild();
        let dir = context.paths.history_dir();
        let jobs = self.history_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let result = match crate::host::spawn_blocking(move || {
                crate::history::reset_ocr_index_for_rebuild(&dir)
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(()) => Err(i18n::t("error.capture.thread_failed")),
            };
            Self::push_history_job(
                &jobs,
                &proxy,
                HistoryJob::OcrRebuildPrepared { generation, result },
            );
        });
    }

    fn run_history_clear_ocr_index(&mut self) {
        let Some(context) = crate::context::get() else {
            return;
        };
        self.cancel_history_ocr_indexer();
        let dir = context.paths.history_dir();
        let jobs = self.history_jobs.clone();
        let proxy = self.proxy.clone();
        crate::host::spawn(async move {
            let job = match crate::host::spawn_blocking(move || {
                crate::history::clear_ocr_index(&dir)
            })
            .await
            {
                Ok(Ok(_)) => HistoryJob::Toast {
                    message: i18n::t("history.ocr_index_cleared"),
                    tone: super::toast::ToastTone::Success,
                    action: None,
                    reload: true,
                },
                Ok(Err(error)) => HistoryJob::Error(error),
                Err(()) => HistoryJob::Error(i18n::t("error.capture.thread_failed")),
            };
            Self::push_history_job(&jobs, &proxy, job);
        });
    }

    /// 设置写入的单一入口：更新内存/磁盘、i18n 与主题，并同步所有窗口。
    fn apply_settings(&mut self, next: crate::settings::StoredSettings, persist: bool) {
        let next = next.sanitized();
        let language_changed = next.language != self.settings.language;
        let hotkeys_changed = next.hotkeys != self.settings.hotkeys;
        let ocr_index_enabled = next.history.ocr_index_enabled;
        let ocr_index_prev = self.settings.history.ocr_index_enabled;
        self.settings = next;
        if !ocr_index_enabled {
            self.cancel_history_ocr_indexer();
        } else if !ocr_index_prev && ocr_index_enabled {
            self.schedule_history_ocr_idle(Duration::from_secs(2));
        }

        if let Some(context) = crate::context::get() {
            context.replace_settings(self.settings.clone());
            if persist {
                // R9: 异步串行落盘，不在 UI 线程同步阻塞写盘；高序号快照自动跳过已过期的待写快照。
                let path = context.paths.settings_file();
                let snapshot = self.settings.clone();
                let seq = self.settings_save_seq.fetch_add(1, Ordering::AcqRel) + 1;
                let seq_counter = Arc::clone(&self.settings_save_seq);
                let write_lock = Arc::clone(&self.settings_save_lock);
                let result_slot = Arc::clone(&self.settings_save_result);
                let proxy = self.proxy.clone();
                crate::host::spawn(async move {
                    let outcome = crate::host::spawn_blocking(move || {
                        let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
                        if seq_counter.load(Ordering::Acquire) != seq {
                            return None;
                        }
                        Some(crate::settings::save_to_path(&path, &snapshot))
                    })
                    .await;
                    if let Ok(Some(res)) = outcome {
                        if let Ok(mut slot) = result_slot.lock() {
                            *slot = Some((seq, res));
                        }
                        wake_event_loop(&proxy);
                    }
                });
                context.events.emit(AppEvent::SettingsChanged);
            }
        } else if persist {
            log::warn!("save settings skipped: app context is not installed");
        }

        crate::i18n::set_language(crate::i18n::resolve_setting(&self.settings.language));
        self.theme = Theme::from_settings(&self.settings);
        let theme = self.theme;
        for view in self.views.values_mut() {
            view.sync(&self.settings, theme);
        }
        if language_changed {
            self.update_window_titles();
        }
        self.apply_theme_all();
        if hotkeys_changed {
            self.apply_hotkeys();
        }
        self.refresh_tray_from_settings();
    }

    fn update_window_titles(&self) {
        for (key, renderer) in &self.renderers {
            renderer.window().set_title(&key.title());
        }
    }

    fn finish_onboarding(&mut self) {
        if self.settings.onboarding_done {
            return;
        }
        self.settings.onboarding_done = true;
        if let Some(context) = crate::context::get() {
            context.replace_settings(self.settings.clone());
            if let Err(error) =
                crate::settings::save_to_path(&context.paths.settings_file(), &self.settings)
            {
                log::warn!("save onboarding state failed: {error}");
            }
            context.events.emit(AppEvent::SettingsChanged);
        }
    }

    fn apply_theme_all(&mut self) {
        let titlebar_theme = window_theme_override(self.theme.mode);
        for (key, renderer) in &mut self.renderers {
            if key.spec().decorations {
                renderer.window().set_theme(titlebar_theme);
            }
            renderer.apply_theme(self.theme, self.system_dark);
        }
        self.request_all_redraw();
    }

    fn request_all_redraw(&self) {
        for renderer in self.renderers.values() {
            renderer.window().request_redraw();
        }
    }

    fn foremost_product_window(&self) -> Option<WindowKey> {
        [
            WindowKey::Preview,
            WindowKey::Hub,
            WindowKey::Settings,
            WindowKey::History,
            WindowKey::Guide,
            WindowKey::CaptureError,
        ]
        .into_iter()
        .find(|key| {
            self.renderers
                .get(key)
                .is_some_and(|renderer| renderer.window().is_visible().unwrap_or(false))
        })
    }

    fn handle_menu_command(&mut self, event_loop: &ActiveEventLoop, command: MenuCommand) {
        log::debug!("native menu command: {command:?}");
        match command {
            MenuCommand::OpenHub => {
                if self.renderers.contains_key(&WindowKey::Hub) {
                    self.reveal_window(event_loop, WindowKey::Hub);
                } else {
                    let _ = self.open_hub(event_loop, HubTab::History);
                }
            }
            MenuCommand::OpenSettings => {
                let _ = self.open_window(event_loop, WindowKey::Settings);
            }
            MenuCommand::OpenHistory => {
                let _ = self.open_window(event_loop, WindowKey::History);
            }
            MenuCommand::Reopen => {
                if crate::capture::native_overlay::shell_is_active() {
                    return;
                }
                if let Some(key) = self.foremost_product_window() {
                    self.reveal_window(event_loop, key);
                } else {
                    let _ = self.open_window(event_loop, WindowKey::Settings);
                }
            }
            MenuCommand::Quit => event_loop.exit(),
            MenuCommand::Capture { mode, delay } => {
                self.pending_silent_direct_ocr = false;
                self.cancel_history_ocr_indexer();
                self.sync_monitors_if_changed(event_loop);
                let delay_ms = match delay {
                    crate::system::menu::DelayChoice::Configured => {
                        self.settings.capture.delay_ms()
                    }
                    crate::system::menu::DelayChoice::Once(delay_ms) => delay_ms,
                };
                crate::capture::dispatch_mode(
                    mode,
                    delay_ms,
                    crate::capture::session::FullscreenTarget::Pointer,
                );
            }
            MenuCommand::LastRegion => {
                self.pending_silent_direct_ocr = false;
                self.cancel_history_ocr_indexer();
                self.sync_monitors_if_changed(event_loop);
                crate::capture::begin_last_region_core(
                    crate::capture::CaptureHost,
                    self.settings.capture.delay_ms(),
                );
            }
            MenuCommand::DirectOcr => {
                self.cancel_history_ocr_indexer();
                self.pending_silent_direct_ocr = self.settings.capture.direct_ocr_mode
                    == crate::settings::DirectOcrMode::SilentCopy;
                self.sync_monitors_if_changed(event_loop);
                crate::capture::dispatch_direct_ocr(self.settings.capture.delay_ms());
            }
            MenuCommand::Fullscreen(choice) => {
                self.pending_silent_direct_ocr = false;
                self.cancel_history_ocr_indexer();
                self.sync_monitors_if_changed(event_loop);
                let target = match choice {
                    crate::system::menu::FullscreenMenuChoice::Pointer => {
                        crate::capture::session::FullscreenTarget::Pointer
                    }
                    crate::system::menu::FullscreenMenuChoice::All => {
                        crate::capture::session::FullscreenTarget::All
                    }
                    crate::system::menu::FullscreenMenuChoice::Monitor(key) => {
                        crate::capture::session::FullscreenTarget::Monitor(key)
                    }
                };
                crate::capture::dispatch_mode(
                    crate::hotkeys::CaptureMode::Fullscreen,
                    self.settings.capture.delay_ms(),
                    target,
                );
            }
            MenuCommand::RecordingStart => {
                self.pending_silent_direct_ocr = false;
                self.cancel_history_ocr_indexer();
                self.sync_monitors_if_changed(event_loop);
                crate::capture::dispatch_recording_core(crate::capture::CaptureHost);
            }
            MenuCommand::RecordingStop => self.record_stop(event_loop),
            MenuCommand::CheckUpdates => self.start_update_check(event_loop),
            MenuCommand::DownloadUpdate => self.start_update_action(event_loop),
            MenuCommand::ExitClickThrough => {
                let changed = crate::pin::native_exit_click_through();
                for label in &changed {
                    if let Some(key) = WindowKey::from_label(label) {
                        if let Some(renderer) = self.renderers.get(&key) {
                            let _ = window_effects::set_click_through(renderer.window(), false);
                        }
                    }
                }
                if !changed.is_empty() {
                    for label in &changed {
                        self.refresh_pin_view(label);
                        self.pin_note(label, i18n::t("pin.note.click_through_off"), false);
                    }
                    self.refresh_tray_click_through();
                }
            }
            MenuCommand::RestoreClosedPin => self.restore_last_closed_pin(event_loop),
            MenuCommand::ToggleAllPins => self.toggle_all_pins_visibility(event_loop),
            MenuCommand::ClipboardPin => self.pin_from_clipboard(event_loop),
            MenuCommand::RecentCopy(id) => {
                let Some(context) = crate::context::get() else {
                    return;
                };
                let dir = context.paths.history_dir();
                crate::host::spawn(async move {
                    let result = crate::host::spawn_blocking(move || {
                        let (_, png) = crate::history::read_entry(&dir, &id)?;
                        let frame = crate::capture::buffer::decode_png(&png)
                            .map_err(|error| error.user_message())?;
                        crate::clipboard::copy_frame_with_png(&frame, &png)
                            .map_err(|error| error.user_message())
                    })
                    .await;
                    match result {
                        Ok(Ok(())) => crate::capture::ui::show_toast_with_tone(
                            &crate::capture::CaptureHost,
                            &i18n::t("history.copied"),
                            super::toast::ToastTone::Success,
                        ),
                        Ok(Err(error)) => crate::capture::ui::show_toast_with_tone(
                            &crate::capture::CaptureHost,
                            &error,
                            super::toast::ToastTone::Danger,
                        ),
                        Err(()) => {}
                    }
                });
            }
            MenuCommand::RecentPin(id) => {
                self.handle_history_commands(event_loop, vec![HistoryCommand::Pin { id }]);
            }
        }
    }

    fn handle_command(&mut self, event_loop: &ActiveEventLoop, command: UiCommand) {
        match command {
            UiCommand::Open(key) => {
                if key == WindowKey::Preview
                    && self.pending_silent_direct_ocr
                    && session::take_pending_preview_ocr(&crate::capture::CaptureHost)
                {
                    self.pending_silent_direct_ocr = false;
                    if let Ok(frame) = session::current_preview_frame(&crate::capture::CaptureHost)
                    {
                        session::close_preview(&crate::capture::CaptureHost);
                        self.start_silent_direct_ocr(frame);
                        return;
                    }
                }
                if key == WindowKey::Preview {
                    self.pending_silent_direct_ocr = false;
                    self.refresh_history_summary_async();
                    self.schedule_history_ocr_idle(Duration::from_secs(3));
                }
                if let Err(error) = self.open_window(event_loop, key) {
                    log::error!("open {} failed: {error}", key.label());
                }
            }
            UiCommand::OpenPreviewOn(monitor) => {
                if self.pending_silent_direct_ocr
                    && session::take_pending_preview_ocr(&crate::capture::CaptureHost)
                {
                    self.pending_silent_direct_ocr = false;
                    if let Ok(frame) = session::current_preview_frame(&crate::capture::CaptureHost)
                    {
                        session::close_preview(&crate::capture::CaptureHost);
                        self.start_silent_direct_ocr(frame);
                        return;
                    }
                }
                self.pending_silent_direct_ocr = false;
                self.refresh_history_summary_async();
                self.schedule_history_ocr_idle(Duration::from_secs(3));
                self.pending_preview_monitor = monitor;
                if let Err(error) = self.open_window(event_loop, WindowKey::Preview) {
                    self.pending_preview_monitor = None;
                    log::error!("open preview failed: {error}");
                }
            }
            UiCommand::Close(key) => self.close_window(event_loop, key),
            UiCommand::Hide(key) => {
                if disposal_for_capture_hide(key) == WindowDisposal::Destroy {
                    self.close_window(event_loop, key);
                } else {
                    self.hide_window(key);
                }
            }
            UiCommand::Focus(key) => {
                if let Some(tab) = HubTab::from_window_key(key) {
                    let _ = self.open_hub(event_loop, tab);
                } else {
                    self.reveal_window(event_loop, key);
                }
            }
            UiCommand::Task(task) => {
                task();
                self.poll_settings_jobs();
                self.poll_pin_jobs(event_loop);
                self.poll_record_jobs(event_loop);
                self.poll_preview_jobs(event_loop);
                self.poll_history_jobs(event_loop);
                self.poll_silent_ocr_jobs(event_loop);
                self.poll_history_ocr_and_summary(event_loop);
                self.pump_feedback_requests(event_loop);
                self.sync_update_state(event_loop);
                if self.sync_tray_recording_state() {
                    self.request_redraw(WindowKey::RecordControl);
                }
            }
            UiCommand::Event(event) => self.handle_app_event(event_loop, event),
            UiCommand::ShowToast(payload) => {
                self.show_toast_payload(event_loop, payload);
                self.refresh_history_summary_async();
                self.schedule_history_ocr_idle(Duration::from_secs(2));
            }
            UiCommand::PushQuickAccess(item) => {
                self.push_quick_access(event_loop, item);
                self.refresh_history_summary_async();
                self.schedule_history_ocr_idle(Duration::from_secs(2));
            }
            UiCommand::PinRetained => self.pin_retained(event_loop),
            UiCommand::PinLevel { key, on_top } => {
                let level = if on_top {
                    WindowLevel::AlwaysOnTop
                } else {
                    WindowLevel::Normal
                };
                for (target, renderer) in &self.renderers {
                    if matches!(target, WindowKey::Pin(_)) && key.is_none_or(|key| key == *target) {
                        renderer.window().set_window_level(level);
                    }
                }
            }
            UiCommand::PinCaptureHide(hide) => {
                if hide {
                    if self.renderers.contains_key(&WindowKey::PinMenu) {
                        self.close_window(event_loop, WindowKey::PinMenu);
                    }
                    let to_hide = collect_visible_pins_for_capture_hide(
                        self.renderers.keys().copied(),
                        &self.manager,
                    );
                    for key in to_hide {
                        if let Some(renderer) = self.renderers.get(&key) {
                            renderer.window().set_visible(false);
                            crate::host::set_native_window_visible(key, false);
                            self.manager.hidden(key);
                            self.repaint_deadlines.remove(&key);
                            self.capture_hidden_pins.insert(key);
                        }
                    }
                } else {
                    let to_restore = take_capture_hidden_pins_to_restore(
                        &mut self.capture_hidden_pins,
                        self.pins_user_hidden,
                        |key| self.renderers.contains_key(&key),
                    );
                    for key in to_restore {
                        if let Some(renderer) = self.renderers.get(&key) {
                            renderer.window().set_window_level(WindowLevel::AlwaysOnTop);
                            renderer.window().set_visible(true);
                            crate::host::set_native_window_visible(key, true);
                            self.manager.created(key);
                            renderer.window().request_redraw();
                        }
                    }
                }
            }
            UiCommand::ScrollStatusChanged => {
                self.sync_scroll_view(WindowKey::Scroll);
                self.request_redraw(WindowKey::Scroll);
            }
            UiCommand::Quit => event_loop.exit(),
        }
    }

    fn escape_hotkey() -> global_hotkey::hotkey::HotKey {
        global_hotkey::hotkey::HotKey::new(None, global_hotkey::hotkey::Code::Escape)
    }

    fn arm_delay_escape(&mut self) {
        if self.delay_escape.is_none() {
            match self.hotkeys.register_temp(Self::escape_hotkey()) {
                Ok(hotkey) => self.delay_escape = Some(hotkey),
                Err(error) => {
                    log::warn!("temporary delay escape hotkey registration failed: {error}");
                }
            }
        }
    }

    fn disarm_delay_escape(&mut self) {
        if let Some(hotkey) = self.delay_escape.take() {
            self.hotkeys.unregister_temp(hotkey);
        }
    }

    fn arm_record_escape(&mut self) {
        if self.record_escape.is_none() {
            match self.hotkeys.register_temp(Self::escape_hotkey()) {
                Ok(hotkey) => self.record_escape = Some(hotkey),
                Err(error) => {
                    log::warn!("temporary record escape hotkey registration failed: {error}");
                }
            }
        }
    }

    fn disarm_record_escape(&mut self) {
        if let Some(hotkey) = self.record_escape.take() {
            self.hotkeys.unregister_temp(hotkey);
        }
    }

    /// 取走抓取宿主投递的延时/失败窗请求。两者都不带自己的计时线程，
    /// 窗口生命周期完全由主线程状态机管理。
    fn pump_feedback_requests(&mut self, event_loop: &ActiveEventLoop) {
        while let Some(request) = super::delay::take_request() {
            if let Err(error) = self.open_window(event_loop, WindowKey::CaptureDelay) {
                log::error!("open capture-delay failed: {error}");
                continue;
            }
            if let Some(view) = self
                .views
                .get_mut(&WindowKey::CaptureDelay)
                .and_then(WindowView::delay)
            {
                view.begin(request.delay_ms, Instant::now());
            }
            self.arm_delay_escape();
            self.request_redraw(WindowKey::CaptureDelay);
        }
        if let Some(error) = super::error::take_request() {
            if let Err(open_error) = self.open_window(event_loop, WindowKey::CaptureError) {
                log::error!("open capture-error failed: {open_error}");
                return;
            }
            if let Some(view) = self
                .views
                .get_mut(&WindowKey::CaptureError)
                .and_then(WindowView::error)
            {
                view.show(error);
            }
            self.request_redraw(WindowKey::CaptureError);
        }
    }

    fn request_redraw(&self, key: WindowKey) {
        if let Some(renderer) = self.renderers.get(&key) {
            renderer.window().request_redraw();
        }
    }

    /// 每次显示提示都按光标当前所在显示器重新锚定工作区右下角。
    fn place_toast(&self, event_loop: &ActiveEventLoop) {
        if let Some(renderer) = self.renderers.get(&WindowKey::Toast) {
            place_toast_bottom_right(renderer.window(), event_loop);
        }
    }

    fn place_quick_access(&self, event_loop: &ActiveEventLoop) {
        if let Some(renderer) = self.renderers.get(&WindowKey::QuickAccess) {
            place_quick_access_corner(
                renderer.window(),
                event_loop,
                self.settings.quick_access.corner,
            );
        }
    }

    fn push_quick_access(
        &mut self,
        event_loop: &ActiveEventLoop,
        item: super::quick_access::QuickAccessItem,
    ) {
        if !self.settings.quick_access.enabled {
            return;
        }
        if let Err(error) = self.open_window(event_loop, WindowKey::QuickAccess) {
            log::error!("open quick-access failed: {error}");
            return;
        }
        let mut requested_size = None;
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::QuickAccess)
            .and_then(WindowView::quick_access)
        {
            view.sync(self.settings.quick_access);
            view.push(item, Instant::now());
            requested_size = view.take_size_request().or(Some(view.size()));
        }
        if let Some(size) = requested_size {
            if let Some(renderer) = self.renderers.get(&WindowKey::QuickAccess) {
                let _ = renderer
                    .window()
                    .request_inner_size(LogicalSize::new(f64::from(size.x), f64::from(size.y)));
            }
        }
        self.place_quick_access(event_loop);
        self.request_redraw(WindowKey::QuickAccess);
    }

    fn handle_quick_access_commands(
        &mut self,
        event_loop: &ActiveEventLoop,
        commands: Vec<super::quick_access::QuickAccessCommand>,
    ) {
        use super::quick_access::QuickAccessCommand;
        for command in commands {
            match command {
                QuickAccessCommand::Dismiss { id } => {
                    let empty = self
                        .views
                        .get_mut(&WindowKey::QuickAccess)
                        .and_then(WindowView::quick_access)
                        .is_none_or(|qa| qa.dismiss(id));
                    if empty {
                        self.close_window(event_loop, WindowKey::QuickAccess);
                    } else {
                        if let Some(size) = self
                            .views
                            .get_mut(&WindowKey::QuickAccess)
                            .and_then(WindowView::quick_access)
                            .and_then(|qa| qa.take_size_request())
                        {
                            if let Some(renderer) = self.renderers.get(&WindowKey::QuickAccess) {
                                let _ = renderer.window().request_inner_size(LogicalSize::new(
                                    f64::from(size.x),
                                    f64::from(size.y),
                                ));
                            }
                            self.place_quick_access(event_loop);
                        }
                        self.request_redraw(WindowKey::QuickAccess);
                    }
                }
                QuickAccessCommand::DismissAll => {
                    self.close_window(event_loop, WindowKey::QuickAccess);
                }
                QuickAccessCommand::Copy { id } => {
                    let Some(frame) = self
                        .views
                        .get_mut(&WindowKey::QuickAccess)
                        .and_then(WindowView::quick_access)
                        .and_then(|qa| qa.card(id))
                        .map(|card| card.frame.clone())
                    else {
                        continue;
                    };
                    let export = self.settings.export.clone();
                    crate::host::spawn(async move {
                        let res = crate::host::spawn_blocking(move || {
                            let output = crate::export::compose_output(frame, &export)?;
                            crate::clipboard::copy_frame(&output)
                                .map_err(|error| error.user_message())
                        })
                        .await;
                        match res {
                            Ok(Ok(())) => crate::capture::ui::show_toast_key(
                                &crate::capture::CaptureHost,
                                "toast.copied",
                            ),
                            Ok(Err(message)) => crate::capture::ui::show_toast_with_tone(
                                &crate::capture::CaptureHost,
                                &message,
                                super::toast::ToastTone::Danger,
                            ),
                            Err(()) => crate::capture::ui::show_toast_key(
                                &crate::capture::CaptureHost,
                                "error.capture.export",
                            ),
                        }
                    });
                }
                QuickAccessCommand::CopyFile { id } => {
                    let Some((frame, mode, saved_path)) = self
                        .views
                        .get_mut(&WindowKey::QuickAccess)
                        .and_then(WindowView::quick_access)
                        .and_then(|qa| qa.card(id))
                        .map(|card| (card.frame.clone(), card.mode, card.saved_path.clone()))
                    else {
                        continue;
                    };
                    let export = self.settings.export.clone();
                    crate::host::spawn(async move {
                        let res = crate::host::spawn_blocking(move || {
                            let path = match saved_path {
                                Some(path) if path.is_file() => path,
                                _ => crate::export_temp::materialize_frame(
                                    &frame, &export, mode, true,
                                )?,
                            };
                            crate::clipboard::copy_file(&path)
                                .map_err(|error| error.user_message())
                        })
                        .await;
                        match res {
                            Ok(Ok(())) => crate::capture::ui::show_toast_key(
                                &crate::capture::CaptureHost,
                                "toast.copied_file",
                            ),
                            Ok(Err(message)) => crate::capture::ui::show_toast_with_tone(
                                &crate::capture::CaptureHost,
                                &message,
                                super::toast::ToastTone::Danger,
                            ),
                            Err(()) => crate::capture::ui::show_toast_key(
                                &crate::capture::CaptureHost,
                                "error.capture.export",
                            ),
                        }
                    });
                }
                QuickAccessCommand::QuickSave { id } => {
                    let Some((frame, mode)) = self
                        .views
                        .get_mut(&WindowKey::QuickAccess)
                        .and_then(WindowView::quick_access)
                        .and_then(|qa| qa.card(id))
                        .map(|card| (card.frame.clone(), card.mode))
                    else {
                        continue;
                    };
                    let export = self.settings.export.clone();
                    crate::host::spawn(async move {
                        let res = crate::host::spawn_blocking(move || {
                            crate::export::quick_save_frame(frame, &export, mode, true)
                        })
                        .await;
                        match res {
                            Ok(Ok(outcome)) => crate::capture::ui::show_saved_toast(
                                &crate::capture::CaptureHost,
                                &outcome.name,
                                outcome.path,
                            ),
                            Ok(Err(message)) => crate::capture::ui::show_toast_with_tone(
                                &crate::capture::CaptureHost,
                                &message,
                                super::toast::ToastTone::Danger,
                            ),
                            Err(()) => crate::capture::ui::show_toast_key(
                                &crate::capture::CaptureHost,
                                "error.capture.export",
                            ),
                        }
                    });
                }
                QuickAccessCommand::Pin { id } => {
                    let Some(frame) = self
                        .views
                        .get_mut(&WindowKey::QuickAccess)
                        .and_then(WindowView::quick_access)
                        .and_then(|qa| qa.card(id))
                        .map(|card| card.frame.clone())
                    else {
                        continue;
                    };
                    let target = self.resolve_pin_cursor_target(event_loop);
                    match crate::pin::native_open_pin(frame, None, target.cursor, target.work) {
                        Ok(pin) => {
                            if let Err(error) =
                                self.open_pin_window_with_scale(event_loop, pin, target.physical_scale)
                            {
                                self.show_toast_payload(
                                    event_loop,
                                    super::toast::ToastPayload::new(
                                        error.to_string(),
                                        super::toast::ToastTone::Danger,
                                    ),
                                );
                            } else {
                                let empty = self
                                    .views
                                    .get_mut(&WindowKey::QuickAccess)
                                    .and_then(WindowView::quick_access)
                                    .is_none_or(|qa| qa.dismiss(id));
                                if empty {
                                    self.close_window(event_loop, WindowKey::QuickAccess);
                                }
                            }
                        }
                        Err(error) => {
                            self.show_toast_payload(
                                event_loop,
                                super::toast::ToastPayload::new(
                                    error,
                                    super::toast::ToastTone::Warning,
                                ),
                            );
                        }
                    }
                }
                QuickAccessCommand::OpenPreview { id } => {
                    let Some(frame) = self
                        .views
                        .get_mut(&WindowKey::QuickAccess)
                        .and_then(WindowView::quick_access)
                        .and_then(|qa| qa.card(id))
                        .map(|card| card.frame.clone())
                    else {
                        continue;
                    };
                    match session::adopt_history_frame(&crate::capture::CaptureHost, frame) {
                        Ok(()) => {
                            let empty = self
                                .views
                                .get_mut(&WindowKey::QuickAccess)
                                .and_then(WindowView::quick_access)
                                .is_none_or(|qa| qa.dismiss(id));
                            if empty {
                                self.close_window(event_loop, WindowKey::QuickAccess);
                            }
                            if let Err(error) = self.open_window(event_loop, WindowKey::Preview) {
                                log::error!("open preview from quick-access failed: {error}");
                            }
                        }
                        Err(error) => {
                            self.show_toast_payload(
                                event_loop,
                                super::toast::ToastPayload::new(
                                    error.user_message(),
                                    super::toast::ToastTone::Danger,
                                ),
                            );
                        }
                    }
                }
                QuickAccessCommand::DragOut { id } => {
                    let Some((frame, mode, saved_path)) = self
                        .views
                        .get_mut(&WindowKey::QuickAccess)
                        .and_then(WindowView::quick_access)
                        .and_then(|qa| qa.card(id))
                        .map(|card| (card.frame.clone(), card.mode, card.saved_path.clone()))
                    else {
                        continue;
                    };
                    let path = match saved_path {
                        Some(path) if path.is_file() => Ok(path),
                        _ => crate::export_temp::materialize_frame(
                            &frame,
                            &self.settings.export,
                            mode,
                            true,
                        ),
                    };
                    match path {
                        Ok(path) => {
                            if let Some(qa) = self
                                .views
                                .get_mut(&WindowKey::QuickAccess)
                                .and_then(WindowView::quick_access)
                            {
                                qa.set_card_saved_path(id, path.clone());
                            }
                            self.run_native_drag_out(event_loop, WindowKey::QuickAccess, path);
                        }
                        Err(error) => {
                            self.show_toast_payload(
                                event_loop,
                                super::toast::ToastPayload::new(
                                    error,
                                    super::toast::ToastTone::Danger,
                                ),
                            );
                        }
                    }
                }
            }
        }
    }

    fn show_toast_payload(
        &mut self,
        event_loop: &ActiveEventLoop,
        payload: super::toast::ToastPayload,
    ) {
        if payload.message.trim().is_empty() {
            return;
        }
        if !matches!(
            payload.action,
            Some(super::toast::ToastAction::OpenOcrInspector)
        ) {
            self.last_silent_ocr = None;
        }
        if let Err(error) = self.open_window(event_loop, WindowKey::Toast) {
            self.last_silent_ocr = None;
            log::error!("open toast failed: {error}");
            return;
        }
        let mut requested_size = None;
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::Toast)
            .and_then(WindowView::toast)
        {
            view.show_payload(payload, Instant::now());
            requested_size = view.take_size_request();
        }
        if let Some(size) = requested_size {
            if let Some(renderer) = self.renderers.get(&WindowKey::Toast) {
                let _ = renderer
                    .window()
                    .request_inner_size(LogicalSize::new(f64::from(size.x), f64::from(size.y)));
            }
        }
        self.place_toast(event_loop);
        self.request_redraw(WindowKey::Toast);
    }

    fn handle_app_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::OpenSettings => {
                let _ = self.open_window(event_loop, WindowKey::Settings);
            }
            AppEvent::OpenHistory => {
                let _ = self.open_window(event_loop, WindowKey::History);
            }
            AppEvent::OpenGuide => {
                let _ = self.open_window(event_loop, WindowKey::Guide);
            }
            AppEvent::Toast(message) => {
                self.show_toast_payload(
                    event_loop,
                    super::toast::ToastPayload::from_message(message),
                );
            }
            AppEvent::ThemeChanged | AppEvent::SettingsChanged | AppEvent::LanguageChanged => {
                self.reload_settings();
            }
            AppEvent::CaptureRequested => {
                // 抓取调度在 capture-host 任务接入；原生壳只保证事件不会丢失。
                log::debug!("capture requested before capture-host migration");
            }
            AppEvent::Quit => event_loop.exit(),
        }
    }

    fn reload_settings(&mut self) {
        let Some(context) = crate::context::get() else {
            return;
        };
        let settings = context.settings();
        self.apply_settings(settings, false);
    }
}

/// 预览保存的原子写盘：编码在写盘前完成，同目录临时文件改名，失败不留半成品
/// （与 `export::write_export` 同一约定；该函数未导出给视图层）。
fn write_preview_export(
    path: &std::path::Path,
    frame: &crate::capture::buffer::Frame,
    format: crate::settings::ExportFormat,
    quality: u8,
) -> Result<(), String> {
    use crate::capture::buffer as buffer;
    let encoded = match format {
        crate::settings::ExportFormat::Png => buffer::encode_png(frame),
        crate::settings::ExportFormat::Jpeg => buffer::encode_jpeg(frame, quality),
        crate::settings::ExportFormat::Webp => buffer::encode_webp(frame, quality),
    }
    .map_err(|error| {
        let message = error.user_message();
        if message.is_empty() {
            i18n::t("error.capture.export")
        } else {
            message
        }
    })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cropmark");
    let partial = path.with_file_name(format!(".{name}.{}.cropmark-part", std::process::id()));
    std::fs::write(&partial, &encoded).map_err(|error| save_path_error(path, &error))?;
    if let Err(error) = std::fs::rename(&partial, path) {
        let _ = std::fs::remove_file(&partial);
        return Err(save_path_error(path, &error));
    }
    log::info!(
        "preview save wrote format={} bytes={} size={}x{}",
        format.extension(),
        encoded.len(),
        frame.width,
        frame.height
    );
    Ok(())
}

fn save_path_error(path: &std::path::Path, error: &std::io::Error) -> String {
    i18n::tp(
        "error.capture.save_to_path",
        &[
            ("path", &path.display().to_string()),
            ("error", &error.to_string()),
        ],
    )
}

impl ApplicationHandler<NativeEvent> for NativeApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.resumed {
            return;
        }
        self.resumed = true;
        // 上次 Windows 更新留给 NSIS 的临时目录（以及异常退出残留）在启动时清理。
        std::thread::spawn(crate::updater::sweep_stale_downloads);
        crate::history::sweep_on_startup();
        crate::record::sweep_stale_temp_files_on_startup();
        crate::export_temp::sweep_on_startup();
        #[cfg(target_os = "macos")]
        crate::dock::install_native();
        self.install_tray(event_loop);
        self.apply_hotkeys();
        self.refresh_history_summary_async();
        self.schedule_history_ocr_idle(Duration::from_secs(4));
        if crate::updates::take_relaunch_failure() {
            let message = crate::updates::record_relaunch_failure();
            self.show_toast_payload(
                event_loop,
                super::toast::ToastPayload::new(message, super::toast::ToastTone::Warning),
            );
        }
        self.spawn_startup_update_check();
        crate::front::native_demote();
        // 托盘不可用的反馈先于空窗口早退：无托盘时必须留下设置入口与可见
        // 通知，`--no-windows` 不能把这些一并压掉。
        let plan = startup_plan(
            self.tray.is_some(),
            self.options.initial_windows.as_deref(),
            crate::settings::should_auto_open_onboarding(self.settings.onboarding_done),
            crate::front::should_open_settings_on_launch(
                cfg!(target_os = "macos"),
                crate::front::launched_at_login(),
            ),
        );
        if plan.tray_feedback {
            // 设置页常驻提示之外，再显示一次可见通知（不是只有日志）。
            self.show_toast_payload(
                event_loop,
                super::toast::ToastPayload::new(
                    tray::unavailable_message(),
                    super::toast::ToastTone::Warning,
                ),
            );
        }
        // 贴图恢复独立于启动窗口计划：托盘常驻（`--no-windows`）时也要恢复
        // 上次仍存在且开启「重启后恢复」的贴图。
        self.restore_pins(event_loop);
        if plan.windows.is_empty() {
            log::info!("native shell started without windows; waiting for UI events");
            crate::logging::startup_ready(self.startup_started, self.tray.is_some());
            return;
        }
        let mut failures = 0;
        for key in plan.windows {
            if let Err(error) = self.open_window(event_loop, key) {
                failures += 1;
                eprintln!("Cropmark: 无法打开窗口 {}: {error}", key.label());
                log::error!("open initial window {} failed: {error}", key.label());
            }
        }
        if failures > 0 && self.renderers.is_empty() {
            event_loop.exit();
        }
        crate::logging::startup_ready(self.startup_started, self.tray.is_some());
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(key) = self.window_keys.get(&window_id).copied() else {
            return;
        };

        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            let state = modifiers.state();
            self.window_modifiers.insert(window_id, state);
            if matches!(key, WindowKey::Hub | WindowKey::Settings) {
                let native_mods = native_modifiers_from_winit(state);
                let updated = match self.views.get_mut(&key) {
                    Some(WindowView::Hub(hub))
                        if hub.active_tab == HubTab::Settings
                            && hub.settings.is_recording_hotkey() =>
                    {
                        hub.settings.update_native_modifiers(native_mods);
                        true
                    }
                    Some(WindowView::Settings(view)) if view.is_recording_hotkey() => {
                        view.update_native_modifiers(native_mods);
                        true
                    }
                    _ => false,
                };
                if updated {
                    self.request_redraw(key);
                }
            }
        }

        if let WindowEvent::KeyboardInput { event: input, .. } = &event {
            if matches!(key, WindowKey::Hub | WindowKey::Settings) {
                let recording = match self.views.get(&key) {
                    Some(WindowView::Hub(hub)) => {
                        hub.active_tab == HubTab::Settings && hub.settings.is_recording_hotkey()
                    }
                    Some(WindowView::Settings(view)) => view.is_recording_hotkey(),
                    _ => false,
                };
                if recording {
                    if let Some(name) = winit_hotkey_record_key_name(
                        &input.logical_key,
                        &input.physical_key,
                        input.state,
                        input.repeat,
                    ) {
                        let state = self
                            .window_modifiers
                            .get(&window_id)
                            .copied()
                            .unwrap_or_default();
                        let native_mods = native_modifiers_from_winit(state);
                        let consumed = match self.views.get_mut(&key) {
                            Some(WindowView::Hub(hub)) => {
                                hub.settings.handle_native_hotkey_input(native_mods, &name)
                            }
                            Some(WindowView::Settings(view)) => {
                                view.handle_native_hotkey_input(native_mods, &name)
                            }
                            _ => false,
                        };
                        if consumed {
                            self.request_redraw(key);
                            return;
                        }
                    }
                }
            }
            if matches!(key, WindowKey::RecordControl | WindowKey::RecordOverlay)
                && input.state.is_pressed()
                && !input.repeat
            {
                let confirming = self
                    .views
                    .get_mut(&WindowKey::RecordControl)
                    .and_then(WindowView::record)
                    .is_some_and(|view| view.confirming_discard());
                if confirming {
                    if matches!(
                        &input.logical_key,
                        winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)
                    ) {
                        if let Some(view) = self
                            .views
                            .get_mut(&WindowKey::RecordControl)
                            .and_then(WindowView::record)
                        {
                            view.cancel_discard_confirm();
                        }
                        self.request_redraw(WindowKey::RecordControl);
                        return;
                    }
                } else if self.record_interactive
                    && matches!(
                        &input.logical_key,
                        winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)
                    )
                {
                    self.set_record_annotating(false);
                    return;
                } else {
                    let phase = session::with_recording(&crate::capture::CaptureHost, |recording| {
                        recording.status().phase
                    });
                    if let Some(command) = record_shortcut(&input.logical_key, phase) {
                        self.handle_record_commands(event_loop, vec![command]);
                        return;
                    }
                }
            }
        }

        if let Some(renderer) = self.renderers.get_mut(&key) {
            let response = renderer.on_window_event(&event);
            if response.repaint {
                renderer.window().request_redraw();
            }
        }

        match event {
            // 系统关闭不同于会话结束后宿主发来的 Close。这里要先通知核心取消。
            WindowEvent::CloseRequested => {
                match key {
                    WindowKey::CaptureDelay => super::delay::request_cancel(),
                    WindowKey::Scroll => {
                        crate::capture::scroll::handle_window_destroyed(
                            &crate::capture::CaptureHost,
                        );
                    }
                    WindowKey::RecordControl | WindowKey::RecordOverlay
                        if session::recording_active(&crate::capture::CaptureHost) =>
                    {
                        self.record_stop(event_loop);
                        return;
                    }
                    _ => {}
                }
                self.close_window(event_loop, key);
            }
            WindowEvent::Focused(true) if key == WindowKey::PinMenu => {
                self.pin_menu_focused = true;
            }
            WindowEvent::Focused(false) if key == WindowKey::PinMenu => {
                if self.renderers.get(&key).is_some_and(|renderer| {
                    close_pin_menu_on_blur(self.pin_menu_focused, renderer.window().has_focus())
                }) {
                    self.close_window(event_loop, WindowKey::PinMenu);
                }
            }
            WindowEvent::Focused(true) if matches!(key, WindowKey::Hub | WindowKey::History) => {
                if key == WindowKey::Hub {
                    if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub) {
                        hub.request_history_reload_if_active();
                    }
                    self.request_redraw(WindowKey::Hub);
                } else {
                    if let Some(view) = self
                        .views
                        .get_mut(&WindowKey::History)
                        .and_then(WindowView::history)
                    {
                        view.request_reload();
                    }
                    self.request_redraw(WindowKey::History);
                }
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop, key),
            WindowEvent::CursorMoved { position, .. } => {
                // 记录跨窗口的光标逻辑坐标：贴图沿光标位置创建，而 winit 的
                // 事件循环没有全局光标查询接口；同时向录屏边框同步事件时刻的
                // 屏幕坐标，避免就绪态调框移动窗口后重绘出现坐标正反馈。
                let screen = self.renderers.get(&key).and_then(|renderer| {
                    let window = renderer.window();
                    let scale = window.scale_factor().max(f64::EPSILON);
                    window.outer_position().ok().map(|origin| {
                        (
                            (f64::from(origin.x) + position.x) / scale,
                            (f64::from(origin.y) + position.y) / scale,
                        )
                    })
                });
                if let Some(screen) = screen {
                    self.last_cursor = Some(screen);
                    if key == WindowKey::RecordOverlay {
                        let pos = egui::pos2(screen.0 as f32, screen.1 as f32);
                        let needs_redraw = self
                            .views
                            .get_mut(&WindowKey::RecordOverlay)
                            .and_then(WindowView::record_border)
                            .is_some_and(|view| {
                                view.set_pointer_screen(Some(pos)) && view.is_ready_dragging()
                            });
                        if needs_redraw {
                            self.request_redraw(WindowKey::RecordOverlay);
                        }
                    }
                }
            }
            WindowEvent::Moved(position) => {
                if key == WindowKey::RecordControl && self.record_control_user_moved {
                    let scale = self
                        .renderers
                        .get(&key)
                        .map(|renderer| renderer.window().scale_factor())
                        .unwrap_or(1.0)
                        .max(f64::EPSILON);
                    let logical = position.to_logical::<f64>(scale);
                    crate::ui::record::set_control_manual_position((logical.x, logical.y));
                }
                if let WindowKey::Pin(_) = key {
                    let label = key.label().into_owned();
                    let scale = self
                        .renderers
                        .get(&key)
                        .map(|renderer| renderer.window().scale_factor())
                        .unwrap_or(1.0)
                        .max(f64::EPSILON);
                    let logical = position.to_logical::<f64>(scale);
                    let moved = crate::pin::native_move_pin(&label, (logical.x, logical.y));
                    for pin in &moved {
                        if pin.label() != label {
                            self.apply_pin_geometry(pin);
                        }
                        self.refresh_pin_view(pin.label());
                    }
                }
            }
            WindowEvent::Resized(size) => {
                let Some(renderer) = self.renderers.get_mut(&key) else {
                    return;
                };
                if matches!(key, WindowKey::Pin(_) | WindowKey::PinMenu)
                    && !pin_resize_is_current(size, renderer.window().inner_size())
                {
                    return;
                }
                if let Some(gpu) = self.gpu.as_ref() {
                    renderer.resize(gpu, size);
                    renderer.window().request_redraw();
                }
                // 窗口边缘/缩放手柄改变贴图尺寸：严格锁定原始宽高比，偏差超过 1.5px 时回正 OS 窗口尺寸。
                // 即使折叠态或触及 MIN_ZOOM/MAX_ZOOM 边界令 native_resize_pin 返回 None，也读权威尺寸回正。
                if let WindowKey::Pin(_) = key {
                    let label = key.label().into_owned();
                    let scale = renderer.window().scale_factor().max(f64::EPSILON);
                    let logical = size.to_logical::<f64>(scale);
                    let updated =
                        crate::pin::native_resize_pin(&label, (logical.width, logical.height));
                    if updated.is_some() {
                        self.refresh_pin_view(&label);
                    }
                    if let Some(pin) = updated.or_else(|| crate::pin::native_pin(&label)) {
                        if pin_size_needs_correction(
                            (pin.state.window_width, pin.state.window_height),
                            (logical.width, logical.height),
                        ) {
                            if let Some(renderer) = self.renderers.get(&key) {
                                let _ = renderer.window().request_inner_size(LogicalSize::new(
                                    pin.state.window_width,
                                    pin.state.window_height,
                                ));
                            }
                        }
                    }
                }
                // 展开全文会改变窗口高度；保持底边不动重新贴回工作区右下。
                if key == WindowKey::Toast {
                    self.place_toast(event_loop);
                } else if key == WindowKey::QuickAccess {
                    self.place_quick_access(event_loop);
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.sync_monitors_if_changed(event_loop);
                if let Some(renderer) = self.renderers.get(&key) {
                    renderer.window().request_redraw();
                }
                if key == WindowKey::Toast {
                    self.place_toast(event_loop);
                } else if key == WindowKey::QuickAccess {
                    self.place_quick_access(event_loop);
                }
                if matches!(key, WindowKey::Pin(_)) {
                    self.clamp_pins(event_loop);
                }
            }
            WindowEvent::HoveredFile(path) => {
                if key == WindowKey::Hub && crate::clipboard::read::is_supported_image_path(&path) {
                    if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub)
                    {
                        hub.set_hovered_file_drop(true);
                    }
                    self.request_redraw(WindowKey::Hub);
                }
            }
            WindowEvent::HoveredFileCancelled => {
                if key == WindowKey::Hub {
                    if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub)
                    {
                        hub.set_hovered_file_drop(false);
                    }
                    self.request_redraw(WindowKey::Hub);
                }
            }
            WindowEvent::DroppedFile(path) => {
                if key == WindowKey::Hub {
                    if let Some(hub) = self.views.get_mut(&WindowKey::Hub).and_then(WindowView::hub)
                    {
                        hub.set_hovered_file_drop(false);
                    }
                    self.request_redraw(WindowKey::Hub);
                    self.pin_from_dropped_file(event_loop, path);
                }
            }
            WindowEvent::ThemeChanged(theme) => {
                if self.theme.mode == ThemeMode::System {
                    self.system_dark = theme == winit::window::Theme::Dark;
                    self.apply_theme_all();
                }
            }
            WindowEvent::Destroyed => {
                if key == WindowKey::CaptureDelay {
                    self.disarm_delay_escape();
                }
                if matches!(key, WindowKey::RecordControl | WindowKey::RecordOverlay) {
                    self.disarm_record_escape();
                    if self.sync_tray_recording_state() && key == WindowKey::RecordOverlay {
                        self.request_redraw(WindowKey::RecordControl);
                    }
                }
                if key == WindowKey::Scroll {
                    crate::capture::scroll::handle_window_destroyed(&crate::capture::CaptureHost);
                }
                let finish_hub_onboarding = key == WindowKey::Hub
                    && self
                        .views
                        .get(&WindowKey::Hub)
                        .is_some_and(|view| matches!(view, WindowView::Hub(hub) if hub.should_finish_onboarding()));
                crate::host::set_native_window_visible(key, false);
                self.renderers.remove(&key);
                self.views.remove(&key);
                self.window_keys.retain(|_, value| *value != key);
                self.window_modifiers.remove(&window_id);
                self.repaint_deadlines.remove(&key);
                self.pin_placements.remove(&key);
        self.capture_hidden_pins.remove(&key);
        self.hidden_pins.remove(&key);
                if disposal_finishes_onboarding(WindowDisposal::Destroy, key)
                    || finish_hub_onboarding
                {
                    self.finish_onboarding();
                }
                // R10: 外部/系统销毁预览窗时同样补齐贴图置顶恢复与 ActiveSession/OCR/QR 清理。
                if key == WindowKey::Preview {
                    self.cancel_preview_ocr_job();
                    self.finish_native_pin_edit();
                    session::close_preview(&crate::capture::CaptureHost);
                }
                if key == WindowKey::PinMenu {
                    self.pin_menu_target = None;
                    self.pin_menu_focused = false;
                }
                // 系统销毁贴图窗口（显示器断开/合成器回收）按用户关闭处理：
                // 清索引与内容，保证下次恢复不重现。主动关闭路径已先删状态，
                // 这里对空 label 是 no-op。
                if matches!(key, WindowKey::Pin(_)) {
                    let label = key.label().into_owned();
                    if crate::pin::native_pin(&label).is_some() {
                        let _ = crate::pin::native_close_pin(&label);
                    }
                    if crate::pin::native_pin_count() == 0 {
                        self.pins_user_hidden = false;
                    }
                    self.refresh_tray_click_through();
                }
                self.manager.closed(key);
                self.sync_activation_policy();
                self.schedule_idle_resource_release();
                if self.options.exit_when_empty && self.renderers.is_empty() {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: NativeEvent) {
        match event {
            NativeEvent::Command(command) => self.handle_command(event_loop, command),
            NativeEvent::Menu(command) => self.handle_menu_command(event_loop, command),
            NativeEvent::Hotkey(id) => {
                if self
                    .delay_escape
                    .as_ref()
                    .is_some_and(|escape| escape.id() == id)
                {
                    self.disarm_delay_escape();
                    super::delay::request_cancel();
                    if let Some(view) = self
                        .views
                        .get_mut(&WindowKey::CaptureDelay)
                        .and_then(WindowView::delay)
                    {
                        view.cancel();
                    }
                    self.close_window(event_loop, WindowKey::CaptureDelay);
                    return;
                }
                if self
                    .record_escape
                    .as_ref()
                    .is_some_and(|escape| escape.id() == id)
                {
                    self.disarm_record_escape();
                    self.record_stop(event_loop);
                    return;
                }
                let Some(target) = self.hotkeys.target(id) else {
                    return;
                };
                let command = match target {
                    HotkeyTarget::Capture(mode) => MenuCommand::Capture {
                        mode,
                        delay: crate::system::menu::DelayChoice::Configured,
                    },
                    HotkeyTarget::ClipboardPin => MenuCommand::ClipboardPin,
                    HotkeyTarget::RepeatLastRegion => MenuCommand::LastRegion,
                    HotkeyTarget::DirectOcr => MenuCommand::DirectOcr,
                    HotkeyTarget::LongCapture => MenuCommand::Capture {
                        mode: crate::hotkeys::CaptureMode::LongCapture,
                        delay: crate::system::menu::DelayChoice::Configured,
                    },
                    HotkeyTarget::Recording => {
                        if crate::capture::session::recording_active(&crate::capture::CaptureHost) {
                            MenuCommand::RecordingStop
                        } else {
                            MenuCommand::RecordingStart
                        }
                    }
                    HotkeyTarget::TogglePins => MenuCommand::ToggleAllPins,
                };
                self.handle_menu_command(event_loop, command);
            }
            NativeEvent::AccessKit(event) => {
                let Some(key) = self.window_keys.get(&event.window_id).copied() else {
                    return;
                };
                if let egui_winit::accesskit_winit::WindowEvent::ActionRequested(request) =
                    event.window_event
                {
                    if let Some(renderer) = self.renderers.get_mut(&key) {
                        renderer.on_accesskit_action_request(request);
                    }
                }
                if let Some(renderer) = self.renderers.get(&key) {
                    renderer.window().request_redraw();
                }
            }
            NativeEvent::RedrawAll => {
                self.poll_settings_jobs();
                self.poll_pin_jobs(event_loop);
                self.poll_record_jobs(event_loop);
                self.poll_preview_jobs(event_loop);
                self.poll_history_jobs(event_loop);
                self.poll_silent_ocr_jobs(event_loop);
                self.poll_history_ocr_and_summary(event_loop);
                self.request_all_redraw();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // 事件循环醒来时的兜底：宿主也可能通过 `run_on_ui` 以外的路径投递。
        self.poll_settings_jobs();
        self.poll_pin_jobs(event_loop);
        self.poll_record_jobs(event_loop);
        self.poll_preview_jobs(event_loop);
        self.poll_history_jobs(event_loop);
        self.poll_silent_ocr_jobs(event_loop);
        self.poll_history_ocr_and_summary(event_loop);
        self.pump_feedback_requests(event_loop);
        self.sync_update_state(event_loop);
        let now = Instant::now();
        // R9: 历史限时撤销到期统一由事件循环定时检查终结，替代每次删除派生 8s 睡眠线程。
        if self
            .history_pending_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.history_pending_deadline = None;
            if let Some(context) = crate::context::get() {
                let dir = context.paths.history_dir();
                let proxy = self.proxy.clone();
                let slot = Arc::clone(&self.history_summary_slot);
                crate::host::spawn(async move {
                    let _ = crate::host::spawn_blocking(move || {
                        if crate::history::sweep_expired_pending(&dir) {
                            let recent = crate::history::recent_entries(
                                &dir,
                                crate::system::menu::RECENT_CAPTURES_MAX,
                            )
                            .into_iter()
                            .map(|entry| crate::system::menu::RecentCaptureItem {
                                label: format_recent_capture_label(&entry),
                                id: entry.id,
                            })
                            .collect::<Vec<_>>();
                            let stats = crate::history::disk_usage(&dir);
                            if let Ok(mut guard) = slot.lock() {
                                *guard = Some((recent, stats));
                            }
                        }
                    })
                    .await;
                    wake_event_loop(&proxy);
                });
            }
        }
        // R6: 空闲低优先级历史库离线 OCR 后台索引。
        self.maybe_start_history_ocr_step(now);
        if let Some(deadline) = self.gpu_release_deadline {
            if now >= deadline {
                self.gpu_release_deadline = None;
                self.release_idle_resources();
            }
        }
        // R10: 离线 OCR 引擎空闲达到 60 秒后自动卸载释放 ONNX/DirectML 会话内存。
        let _ = super::ocr::runtime().unload_idle(OCR_IDLE_TIMEOUT);
        let mut due = Vec::new();
        self.repaint_deadlines.retain(|key, deadline| {
            if *deadline <= now {
                due.push(*key);
                false
            } else {
                true
            }
        });
        for key in due {
            if let Some(renderer) = self.renderers.get(&key) {
                renderer.window().request_redraw();
            }
        }
        // R11: 取消无窗口待机期的 2 秒周期显示器轮询；所有定时条件均空时进入
        // 真正的 `ControlFlow::Wait`，托盘常驻静置保持 0% CPU。
        let base_next = next_wait_deadline(
            self.repaint_deadlines.values().min().copied(),
            self.gpu_release_deadline,
            super::ocr::runtime().next_idle_deadline(OCR_IDLE_TIMEOUT),
        );
        let next = [
            base_next,
            self.history_pending_deadline,
            self.history_ocr_indexer.next_at,
        ]
        .into_iter()
        .flatten()
        .min();
        event_loop.set_control_flow(match next {
            Some(deadline) => ControlFlow::WaitUntil(deadline),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.disarm_delay_escape();
        self.disarm_record_escape();
        self.hotkeys.unregister_all_temp();
        self.hotkeys.unregister_active();
        crate::capture::scroll::shutdown(&crate::capture::CaptureHost);
        self.tray = None;
        // 退出前同步落盘贴图（防抖窗口内的几何/变换不丢），但不删除存储：
        // 下次启动由「重启后恢复」决定是否恢复。
        crate::pin::native_shutdown();
        crate::history::sweep_pending(&crate::history::history_dir());
        for key in self.manager.close_all() {
            log::info!("native window released at exit: {}", key.label());
        }
        self.renderers.clear();
        self.views.clear();
        self.window_keys.clear();
        self.window_modifiers.clear();
        self.repaint_deadlines.clear();
        self.pin_placements.clear();
    }
}

/// 共享的 wgpu 设备。多个窗口各有一个 surface/renderer，设备只创建一次。
struct GpuShared {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    max_texture_side: usize,
}

/// Windows 图形后端三级安全回退策略（R9）：
/// DX12 硬件 → DX12 WARP 软件回退 (`force_fallback_adapter: true`) → GL 回退；
/// 绝不启用 Vulkan 以免在部分 Intel 核显驱动的 `igvk64.dll` 内崩溃。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GpuAttempt {
    label: &'static str,
    backends: wgpu::Backends,
    force_fallback_adapter: bool,
}

fn gpu_fallback_plan(is_windows: bool) -> Vec<GpuAttempt> {
    if is_windows {
        vec![
            GpuAttempt {
                label: "dx12-hardware",
                backends: wgpu::Backends::DX12,
                force_fallback_adapter: false,
            },
            GpuAttempt {
                label: "dx12-warp",
                backends: wgpu::Backends::DX12,
                force_fallback_adapter: true,
            },
            GpuAttempt {
                label: "gl-fallback",
                backends: wgpu::Backends::GL,
                force_fallback_adapter: false,
            },
        ]
    } else {
        vec![
            GpuAttempt {
                label: "default-hardware",
                backends: wgpu::Backends::all(),
                force_fallback_adapter: false,
            },
            GpuAttempt {
                label: "default-fallback",
                backends: wgpu::Backends::all(),
                force_fallback_adapter: true,
            },
        ]
    }
}

/// 透明窗口 CompositeAlphaMode 择优顺序（R1/R5）：
/// `PreMultiplied` → `PostMultiplied` → `Auto`。
fn pick_alpha_mode(
    transparent: bool,
    supported: &[wgpu::CompositeAlphaMode],
) -> wgpu::CompositeAlphaMode {
    if !transparent {
        return if supported.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            wgpu::CompositeAlphaMode::Auto
        };
    }
    if supported.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else if supported.contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
        wgpu::CompositeAlphaMode::PostMultiplied
    } else {
        wgpu::CompositeAlphaMode::Auto
    }
}

impl GpuShared {
    fn instance_descriptor_for(backends: wgpu::Backends) -> wgpu::InstanceDescriptor {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = backends;
        if cfg!(target_os = "windows") && backends.contains(wgpu::Backends::DX12) {
            // Windows DX12 启用 DirectComposition Visual 交换链（DxgiFromVisual），
            // 让透明圆角浮层与半透明贴图支持 PreMultiplied 合成，同时保持不透明窗口的 Opaque 模式。
            descriptor.backend_options.dx12.presentation_system =
                wgpu::Dx12SwapchainKind::DxgiFromVisual;
        }
        descriptor
    }

    #[cfg(test)]
    fn instance_descriptor() -> wgpu::InstanceDescriptor {
        let backends = if cfg!(target_os = "windows") {
            // Windows 优先 DX12，绝不默认触发 Vulkan（避免部分 Intel 驱动 igvk64.dll 崩溃）。
            wgpu::Backends::DX12
        } else {
            wgpu::Backends::all()
        };
        Self::instance_descriptor_for(backends)
    }

    fn instance_for(backends: wgpu::Backends) -> wgpu::Instance {
        wgpu::Instance::new(Self::instance_descriptor_for(backends))
    }

    fn request_device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue), NativeError> {
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .map_err(|error| NativeError(format!("创建 wgpu 设备失败: {error}")))
    }

    /// 离屏渲染（`--render-ui`）无窗口初始化，沿用与交互窗口相同的三级回退链。
    fn new_headless() -> Result<Self, NativeError> {
        let plan = gpu_fallback_plan(cfg!(target_os = "windows"));
        let mut last_error = String::new();
        let mut cached: Option<(wgpu::Backends, wgpu::Instance)> = None;
        for step in plan {
            let instance = match cached.take() {
                Some((backends, existing)) if backends == step.backends => existing,
                _ => Self::instance_for(step.backends),
            };
            match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: step.force_fallback_adapter,
                ..Default::default()
            })) {
                Ok(adapter) => match Self::request_device(&adapter) {
                    Ok((device, queue)) => {
                        let info = adapter.get_info();
                        log::info!(
                            "wgpu headless ready tier={} backend={:?} device={:?}",
                            step.label,
                            info.backend,
                            info.device_type
                        );
                        let max_texture_side = device.limits().max_texture_dimension_2d as usize;
                        return Ok(Self {
                            instance,
                            adapter,
                            device,
                            queue,
                            max_texture_side,
                        });
                    }
                    Err(err) => {
                        log::warn!("wgpu headless tier={} device failed: {err}", step.label);
                        last_error = err.0;
                    }
                },
                Err(err) => {
                    log::warn!("wgpu headless tier={} adapter failed: {err}", step.label);
                    last_error = format!("没有可用的 GPU adapter: {err}");
                }
            }
            cached = Some((step.backends, instance));
        }
        Err(NativeError(last_error))
    }

    /// 交互窗口首次初始化：在 Windows 按 DX12 硬件 → DX12 WARP → GL 回退，并同步创建兼容 Surface。
    fn new_for_window(window: &Arc<Window>) -> Result<(Self, wgpu::Surface<'static>), NativeError> {
        let plan = gpu_fallback_plan(cfg!(target_os = "windows"));
        let mut last_error = String::new();
        let mut cached: Option<(wgpu::Backends, wgpu::Instance, wgpu::Surface<'static>)> = None;
        for step in plan {
            let (instance, surface) = match cached.take() {
                Some((backends, existing_instance, existing_surface))
                    if backends == step.backends =>
                {
                    (existing_instance, existing_surface)
                }
                _ => {
                    let inst = Self::instance_for(step.backends);
                    match create_surface(&inst, window) {
                        Ok(surf) => (inst, surf),
                        Err(err) => {
                            log::warn!("wgpu tier={} surface failed: {err}", step.label);
                            last_error = err.0;
                            continue;
                        }
                    }
                }
            };
            match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: step.force_fallback_adapter,
                ..Default::default()
            })) {
                Ok(adapter) => match Self::request_device(&adapter) {
                    Ok((device, queue)) => {
                        let info = adapter.get_info();
                        log::info!(
                            "wgpu ready tier={} backend={:?} device={:?}",
                            step.label,
                            info.backend,
                            info.device_type
                        );
                        let max_texture_side = device.limits().max_texture_dimension_2d as usize;
                        return Ok((
                            Self {
                                instance,
                                adapter,
                                device,
                                queue,
                                max_texture_side,
                            },
                            surface,
                        ));
                    }
                    Err(err) => {
                        log::warn!("wgpu tier={} device failed: {err}", step.label);
                        last_error = err.0;
                    }
                },
                Err(err) => {
                    log::warn!("wgpu tier={} adapter failed: {err}", step.label);
                    last_error = format!("没有可用的 GPU adapter: {err}");
                }
            }
            cached = Some((step.backends, instance, surface));
        }
        Err(NativeError(last_error))
    }
}

struct WindowRenderer {
    window: Arc<Window>,
    context: egui::Context,
    input: egui_winit::State,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// R9: 交互窗口直出 swapchain，移除每窗整窗离屏纹理与全屏 blit 拷贝。
    renderer: egui_wgpu::Renderer,
    /// 透明窗口（贴图/贴图菜单/Toast/倒计时/错误窗/录制边框）清屏为透明；
    /// 其余窗口仍用主题背景，避免普通窗口透出桌面。
    transparent: bool,
}

struct RenderOutcome {
    request: Option<ViewRequest>,
    repaint_delay: Option<Duration>,
}

/// egui 的 has_requested_repaint 也包含延时请求。只有零延时需要立即唤醒，
/// 中途的输入帧不能把已经约好的计时器推迟。
fn schedule_repaint(
    deadlines: &mut BTreeMap<WindowKey, Instant>,
    key: WindowKey,
    now: Instant,
    delay: Option<Duration>,
) -> bool {
    let Some(delay) = delay else {
        deadlines.remove(&key);
        return false;
    };
    if delay.is_zero() {
        return true;
    }
    if let Some(deadline) = now.checked_add(delay) {
        deadlines
            .entry(key)
            .and_modify(|existing| *existing = (*existing).min(deadline))
            .or_insert(deadline);
    }
    false
}

struct RenderInit<'a> {
    event_loop: &'a ActiveEventLoop,
    proxy: &'a EventLoopProxy<NativeEvent>,
    theme: Theme,
    system_dark: bool,
    fonts: &'a egui::FontDefinitions,
}

impl WindowRenderer {
    fn create_first(
        window: Arc<Window>,
        init: &RenderInit<'_>,
        transparent: bool,
    ) -> Result<(Self, GpuShared), NativeError> {
        let (gpu, surface) = GpuShared::new_for_window(&window)?;
        let renderer = Self::build(&gpu, surface, window, init, transparent)?;
        Ok((renderer, gpu))
    }

    fn new(
        gpu: &GpuShared,
        window: Arc<Window>,
        init: &RenderInit<'_>,
        transparent: bool,
    ) -> Result<Self, NativeError> {
        let surface = create_surface(&gpu.instance, &window)?;
        Self::build(gpu, surface, window, init, transparent)
    }

    fn build(
        gpu: &GpuShared,
        surface: wgpu::Surface<'static>,
        window: Arc<Window>,
        init: &RenderInit<'_>,
        transparent: bool,
    ) -> Result<Self, NativeError> {
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
            .ok_or_else(|| NativeError("窗口 surface 不支持任何格式".into()))?;
        // Match the PNG path and egui's gamma-space blending on surfaces that
        // support both views. This avoids dark seams on translucent rounded edges.
        let capabilities = surface.get_capabilities(&gpu.adapter);
        let unorm = config.format.remove_srgb_suffix();
        if capabilities.formats.contains(&unorm) {
            config.format = unorm;
        }
        config.present_mode = wgpu::PresentMode::Fifo;
        config.desired_maximum_frame_latency = 2;
        config.alpha_mode = pick_alpha_mode(transparent, &capabilities.alpha_modes);
        surface.configure(&gpu.device, &config);

        let context = egui::Context::default();
        context.enable_accesskit();
        context.set_fonts(init.fonts.clone());
        init.theme.apply(&context, init.system_dark);

        let mut input = egui_winit::State::new(
            context.clone(),
            ViewportId::ROOT,
            &*window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(gpu.max_texture_side),
        );
        input.init_accesskit(init.event_loop, &window, init.proxy.clone());
        let ime_proxy = init.proxy.clone();
        crate::platform::macos_ime::register_window(
            &window,
            Box::new(move || wake_event_loop(&ime_proxy)),
        );

        let renderer = egui_wgpu::Renderer::new(&gpu.device, config.format, Default::default());

        Ok(Self {
            window,
            context,
            input,
            surface,
            config,
            renderer,
            transparent,
        })
    }

    fn supports_surface_alpha(&self) -> bool {
        self.transparent
            && matches!(
                self.config.alpha_mode,
                wgpu::CompositeAlphaMode::PreMultiplied | wgpu::CompositeAlphaMode::PostMultiplied
            )
    }

    fn window(&self) -> &Arc<Window> {
        &self.window
    }

    fn apply_theme(&self, theme: Theme, system_dark: bool) {
        theme.apply(&self.context, system_dark);
    }

    fn flush_macos_ime_commits(&mut self) -> bool {
        let commits = crate::platform::macos_ime::take_commits(&self.window);
        let had = !commits.is_empty();
        for text in commits {
            let ime_event = WindowEvent::Ime(winit::event::Ime::Commit(text));
            let _ = self.input.on_window_event(&self.window, &ime_event);
        }
        had
    }

    fn on_window_event(&mut self, event: &WindowEvent) -> egui_winit::EventResponse {
        let flushed = self.flush_macos_ime_commits();
        if let WindowEvent::KeyboardInput { event: key_ev, .. } = event {
            if key_ev.state.is_pressed()
                && crate::platform::macos_ime::consume_suppressed_keydown(&self.window)
            {
                return egui_winit::EventResponse {
                    consumed: true,
                    repaint: true,
                };
            }
        }
        if matches!(event, WindowEvent::Focused(true)) && self.input.allow_ime() {
            crate::platform::macos_ime::activate_input_context(&self.window);
        }
        let mut response = self.input.on_window_event(&self.window, event);
        if flushed {
            response.repaint = true;
        }
        response
    }

    fn on_accesskit_action_request(&mut self, request: egui::accesskit::ActionRequest) {
        self.input.on_accesskit_action_request(request);
    }

    fn resize(&mut self, gpu: &GpuShared, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            return;
        }
        if self.config.width == size.width && self.config.height == size.height {
            return;
        }
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&gpu.device, &self.config);
    }

    fn apply_texture_updates(&mut self, gpu: &GpuShared, delta: &mut egui::TexturesDelta) {
        for (id, deltas) in delta.set.drain() {
            for image_delta in deltas {
                self.renderer
                    .update_texture(&gpu.device, &gpu.queue, id, &image_delta);
            }
        }
    }

    fn free_textures(&mut self, delta: &mut egui::TexturesDelta) {
        for id in delta.free.drain() {
            self.renderer.free_texture(&id);
        }
    }

    fn clear_color(&self, background: egui::Color32) -> wgpu::Color {
        if self.supports_surface_alpha() {
            return wgpu::Color::TRANSPARENT;
        }
        let clear = if self.config.format.is_srgb() {
            egui::Rgba::from(background)
        } else {
            let [r, g, b, a] = background.to_array().map(|n| f32::from(n) / 255.0);
            egui::Rgba::from_rgba_premultiplied(r, g, b, a)
        };
        wgpu::Color {
            r: clear.r() as f64,
            g: clear.g() as f64,
            b: clear.b() as f64,
            a: clear.a() as f64,
        }
    }

    fn render(
        &mut self,
        gpu: &GpuShared,
        theme: Theme,
        system_dark: bool,
        mut draw: impl FnMut(&mut egui::Ui) -> Option<ViewRequest>,
    ) -> RenderOutcome {
        let _ = self.flush_macos_ime_commits();
        let raw_input = self.input.take_egui_input(&self.window);
        let mut request = None;
        let mut full_output = self.context.run_ui(raw_input, |root| {
            request = draw(root);
        });
        let egui::FullOutput {
            platform_output,
            viewport_output,
            ..
        } = &mut full_output;
        // 每个原生窗口都有独立的 ROOT。贴图拖动等命令必须交给对应的 winit 窗口。
        let repaint_delay = viewport_output
            .remove(&ViewportId::ROOT)
            .map(|output| {
                if !output.commands.is_empty() {
                    egui_winit::process_viewport_commands(
                        &self.context,
                        &mut egui::ViewportInfo::default(),
                        output.commands,
                        &self.window,
                        &mut Vec::new(),
                    );
                }
                output.repaint_delay
            })
            .filter(|delay| *delay < Duration::MAX);
        self.input
            .handle_platform_output(&self.window, std::mem::take(platform_output));
        crate::platform::macos_ime::set_ime_allowed(&self.window, self.input.allow_ime());

        // 无论表面当前是否可呈现，纹理上传与回收都必须完成，避免 egui 纹理状态堆积。
        self.apply_texture_updates(gpu, &mut full_output.textures_delta);
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&gpu.device, &self.config);
                self.free_textures(&mut full_output.textures_delta);
                return RenderOutcome {
                    request,
                    repaint_delay: Some(Duration::ZERO),
                };
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => {
                self.free_textures(&mut full_output.textures_delta);
                return RenderOutcome {
                    request,
                    repaint_delay,
                };
            }
        };

        let clear = self.clear_color(theme.palette(system_dark).bg);
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let clipped = self
            .context
            .tessellate(full_output.shapes, full_output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: full_output.pixels_per_point,
        };
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("cropmark-ui-direct"),
            });
        let user_command_buffers =
            self.renderer
                .update_buffers(&gpu.device, &gpu.queue, &mut encoder, &clipped, &screen);
        {
            let attachment = Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            });
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cropmark-ui-direct"),
                color_attachments: &[attachment],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.renderer
                .render(&mut pass.forget_lifetime(), &clipped, &screen);
        }
        gpu.queue
            .submit(user_command_buffers.into_iter().chain([encoder.finish()]));
        gpu.queue.present(frame);
        self.free_textures(&mut full_output.textures_delta);

        RenderOutcome {
            request,
            repaint_delay,
        }
    }
}

impl Drop for WindowRenderer {
    fn drop(&mut self) {
        crate::platform::macos_ime::unregister_window(&self.window);
    }
}

/// `raw-window-handle` 为 `Arc<Window>` 同时实现 window 与 display handle，
/// `create_surface` 会把 Arc 的所有权收进 surface，因此返回 `'static` surface；
/// surface 与 `Arc<Window>` 一起存于 `WindowRenderer`，窗口销毁前先 drop。
fn create_surface(
    instance: &wgpu::Instance,
    window: &Arc<Window>,
) -> Result<wgpu::Surface<'static>, NativeError> {
    instance
        .create_surface(window.clone())
        .map_err(|error| NativeError(format!("创建 wgpu surface 失败: {error}")))
}

fn center_on_current_monitor(window: &Window) {
    let Some(monitor) = window.current_monitor() else {
        return;
    };
    let scale = monitor.scale_factor();
    let monitor_position = monitor.position().to_logical::<f64>(scale);
    let monitor_size = monitor.size().to_logical::<f64>(scale);
    let window_size = window.outer_size().to_logical::<f64>(scale);
    let (x, y) = centered_origin(
        (monitor_position.x, monitor_position.y),
        (monitor_size.width, monitor_size.height),
        (window_size.width, window_size.height),
    );
    window.set_outer_position(LogicalPosition::new(x, y));
}

/// 在目标显示器物理像素空间内计算居中外框起点（Windows / Linux 跨屏异构 DPI 安全）。
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn centered_physical_on_monitor(
    target: &crate::capture::geometry::MonitorGeom,
    window_logical_size: (f64, f64),
) -> (i32, i32) {
    let scale = if target.scale.is_finite() && target.scale > 0.0 {
        target.scale
    } else {
        1.0
    };
    let (x, y) = centered_origin(
        (f64::from(target.physical_x), f64::from(target.physical_y)),
        (
            f64::from(target.physical_width),
            f64::from(target.physical_height),
        ),
        (window_logical_size.0 * scale, window_logical_size.1 * scale),
    );
    (x.round() as i32, y.round() as i32)
}

/// 在目标显示器 CG 顶原点逻辑空间内计算居中外框起点（macOS 异构 DPI 安全）。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn centered_logical_on_monitor(
    target: &crate::capture::geometry::MonitorGeom,
    window_logical_size: (f64, f64),
) -> (f64, f64) {
    let rect = target.top_origin_logical_rect();
    centered_origin((rect.x, rect.y), (rect.width, rect.height), window_logical_size)
}

/// R5: 将预览窗口居中锚定到目标窗口所在的显示器（支持跨屏异构 DPI）。
fn center_on_target_monitor(window: &Window, target: &crate::capture::geometry::MonitorGeom) {
    let current_scale = window.scale_factor().max(f64::EPSILON);
    let outer = window.outer_size().to_logical::<f64>(current_scale);
    let spec_size = WindowKey::Preview.spec().initial_size;
    let window_logical = if outer.width > 1.0 && outer.height > 1.0 {
        (outer.width, outer.height)
    } else {
        (f64::from(spec_size.0), f64::from(spec_size.1))
    };
    #[cfg(target_os = "macos")]
    {
        let (x, y) = centered_logical_on_monitor(target, window_logical);
        window.set_outer_position(LogicalPosition::new(x, y));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let (x, y) = centered_physical_on_monitor(target, window_logical);
        window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
    }
}

/// Toast 固定在工作区右下角，使用与旧实现相同的 32px 留白。
///
/// 工作区按光标所在显示器查询：macOS Dock、Windows 任务栏、X11 面板
/// 不会盖住提示；多显示器下跟随光标，与旧版 `monitor.work_area()` 留白一致。
fn place_toast_bottom_right(window: &Window, event_loop: &ActiveEventLoop) {
    let Some(area) = work_area::cursor_work_area(window, event_loop) else {
        return;
    };
    let scale = window.scale_factor();
    let window_size = window.outer_size().to_logical::<f64>(scale);
    let (x, y) = bottom_right_origin(
        area.position,
        area.size,
        (window_size.width, window_size.height),
        TOAST_MARGIN as f64,
    );
    window.set_outer_position(LogicalPosition::new(x, y));
}

fn place_quick_access_corner(
    window: &Window,
    event_loop: &ActiveEventLoop,
    corner: crate::settings::QuickAccessCorner,
) {
    let area = work_area::cursor_work_area(window, event_loop);
    let scale = window.scale_factor().max(f64::EPSILON);
    let window_size = window.outer_size().to_logical::<f64>(scale);
    let size = egui::Vec2::new(window_size.width as f32, window_size.height as f32);
    let (x, y) = super::quick_access::quick_access_origin(area, size, corner);
    window.set_outer_position(LogicalPosition::new(x, y));
}

fn record_shortcut(
    key: &winit::keyboard::Key,
    phase: Option<crate::record::RecordingPhase>,
) -> Option<super::record::RecordCommand> {
    use super::record::RecordCommand;
    use crate::record::RecordingPhase::*;
    use winit::keyboard::{Key, NamedKey};

    match (key, phase?) {
        (Key::Named(NamedKey::Space), Ready) => Some(RecordCommand::Start),
        (Key::Named(NamedKey::Space), Recording) => Some(RecordCommand::Pause),
        (Key::Named(NamedKey::Space), Paused) => Some(RecordCommand::Resume),
        (Key::Named(NamedKey::Escape), Ready | Countdown | Recording | Paused) => {
            Some(RecordCommand::Stop)
        }
        _ => None,
    }
}

/// 把录制边框窗口摆到确认区域上（逻辑坐标，左上原点）。
fn place_record_overlay(window: &Window) {
    let Some((x, y, width, height)) = crate::ui::record::overlay_bounds() else {
        return;
    };
    window.set_outer_position(LogicalPosition::new(x, y));
    let _ = window.request_inner_size(LogicalSize::new(width.max(1.0), height.max(1.0)));
}

/// 长截图控制窗按选区给出的放置参数落在选区旁。
fn place_scroll_control(window: &Window) {
    let Some(placement) = crate::ui::scroll::placement() else {
        return;
    };
    window.set_outer_position(winit::dpi::PhysicalPosition::new(
        placement.physical_x,
        placement.physical_y,
    ));
    let _ = window.request_inner_size(LogicalSize::new(
        placement.width.max(1.0),
        placement.height.max(1.0),
    ));
}

/// 控制条显示后将键盘焦点交还给截取目标，让滚轮继续作用于原窗口。
#[cfg(any(windows, target_os = "macos"))]
fn restore_scroll_focus(window: &Window) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return;
    };
    #[cfg(windows)]
    if let RawWindowHandle::Win32(raw) = handle.as_raw() {
        let hwnd = windows::Win32::Foundation::HWND(raw.hwnd.get() as *mut _);
        crate::capture::native_overlay::show_scroll_control_unfocused(hwnd);
    }
    #[cfg(target_os = "macos")]
    if let RawWindowHandle::AppKit(raw) = handle.as_raw() {
        // SAFETY: 在主线程读取 winit 持有的 NSView，控制窗关闭前解除还焦。
        let view = unsafe { &*raw.ns_view.as_ptr().cast::<objc2_app_kit::NSView>() };
        if let Some(ns_window) = view.window() {
            let ptr = objc2::rc::Retained::as_ptr(&ns_window).cast_mut().cast();
            crate::capture::native_overlay::show_scroll_control_unfocused(ptr);
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn restore_scroll_focus(_window: &Window) {}

/// 录屏控制条优先停在录制区域下方，放不下时换到上方，并钳在显示器内；
/// 传入当前视图所需高度以避免就绪态（128px）或展开态在调框/唤回时被压回 96px。
fn place_record_control(window: &Window, desired_height: Option<f32>) {
    let bounds = desired_height
        .and_then(crate::ui::record::control_bounds_for_height)
        .or_else(crate::ui::record::control_bounds);
    let Some((x, y, width, height)) = bounds else {
        return;
    };
    window.set_outer_position(LogicalPosition::new(x, y));
    let _ = window.request_inner_size(LogicalSize::new(width.max(1.0), height.max(1.0)));
}

/// 右下角锚点（逻辑坐标）。负坐标显示器同样适用，窗口不会被推到工作区外。
fn monitor_signature(state: &MenuState) -> String {
    state
        .monitors
        .iter()
        .map(|monitor| monitor.key.as_str())
        .collect::<Vec<_>>()
        .join(";")
}

pub fn bottom_right_origin(
    monitor_position: (f64, f64),
    monitor_size: (f64, f64),
    window_size: (f64, f64),
    margin: f64,
) -> (f64, f64) {
    let x = monitor_position.0 + (monitor_size.0 - window_size.0 - margin).max(margin);
    let y = monitor_position.1 + (monitor_size.1 - window_size.1 - margin).max(margin);
    (x.round(), y.round())
}

/// 把窗口居中到指定显示器（逻辑坐标）。负坐标显示器同样适用。
pub fn centered_origin(
    monitor_position: (f64, f64),
    monitor_size: (f64, f64),
    window_size: (f64, f64),
) -> (f64, f64) {
    let x = monitor_position.0 + (monitor_size.0 - window_size.0).max(0.0) / 2.0;
    let y = monitor_position.1 + (monitor_size.1 - window_size.1).max(0.0) / 2.0;
    (x.round(), y.round())
}

fn native_modifiers_from_winit(
    state: winit::keyboard::ModifiersState,
) -> super::settings::NativeModifiers {
    super::settings::NativeModifiers {
        ctrl: state.control_key(),
        alt: state.alt_key(),
        shift: state.shift_key(),
        super_key: state.super_key(),
    }
}

/// 根据 winit 键盘事件状态决定热键录制直通键名。
/// Windows 对 `VK_SNAPSHOT`（PrintScreen）仅派发 `WM_KEYUP`/`WM_SYSKEYUP`（`ElementState::Released`）
/// 而不发 `WM_KEYDOWN`，因此对非重复 `PrintScreen` 同时接受 `Pressed` 与 `Released`；
/// 支持 `Pressed` 的平台在 `Pressed` 时即退出录制态，后续 `Released` 不会重复触发。
fn winit_hotkey_record_key_name(
    logical: &winit::keyboard::Key,
    physical: &winit::keyboard::PhysicalKey,
    state: winit::event::ElementState,
    repeat: bool,
) -> Option<String> {
    if repeat {
        return None;
    }
    let name = winit_hotkey_key_name(logical, physical)?;
    if state.is_pressed() || name == "PrintScreen" {
        Some(name)
    } else {
        None
    }
}

/// 将 winit 原生键盘事件映射为设置页热键规范键名（支持 PrintScreen、Insert、F13–F24 与符号键）。
/// 纯修饰键返回 `None`，避免按下修饰键即结束录制。
fn winit_hotkey_key_name(
    logical: &winit::keyboard::Key,
    physical: &winit::keyboard::PhysicalKey,
) -> Option<String> {
    use winit::keyboard::{Key as WKey, KeyCode, NamedKey, PhysicalKey};

    if matches!(
        logical,
        WKey::Named(
            NamedKey::Control
                | NamedKey::Alt
                | NamedKey::AltGraph
                | NamedKey::Shift
                | NamedKey::Super
                | NamedKey::Meta
        )
    ) {
        return None;
    }

    if let PhysicalKey::Code(code) = physical {
        let name = match code {
            KeyCode::ControlLeft
            | KeyCode::ControlRight
            | KeyCode::AltLeft
            | KeyCode::AltRight
            | KeyCode::ShiftLeft
            | KeyCode::ShiftRight
            | KeyCode::SuperLeft
            | KeyCode::SuperRight => return None,
            KeyCode::Escape => Some("Esc"),
            KeyCode::PrintScreen => Some("PrintScreen"),
            KeyCode::Insert => Some("Insert"),
            KeyCode::Tab => Some("Tab"),
            KeyCode::Enter => Some("Enter"),
            KeyCode::Backspace => Some("Backspace"),
            KeyCode::Delete => Some("Delete"),
            KeyCode::Home => Some("Home"),
            KeyCode::End => Some("End"),
            KeyCode::PageUp => Some("PageUp"),
            KeyCode::PageDown => Some("PageDown"),
            KeyCode::ArrowUp => Some("Up"),
            KeyCode::ArrowDown => Some("Down"),
            KeyCode::ArrowLeft => Some("Left"),
            KeyCode::ArrowRight => Some("Right"),
            KeyCode::Space => Some("Space"),
            KeyCode::Minus => Some("-"),
            KeyCode::Equal => Some("="),
            KeyCode::BracketLeft => Some("["),
            KeyCode::BracketRight => Some("]"),
            KeyCode::Backslash => Some("\\"),
            KeyCode::Semicolon => Some(";"),
            KeyCode::Quote => Some("'"),
            KeyCode::Comma => Some(","),
            KeyCode::Period => Some("."),
            KeyCode::Slash => Some("/"),
            KeyCode::Backquote => Some("`"),
            KeyCode::KeyA => Some("A"),
            KeyCode::KeyB => Some("B"),
            KeyCode::KeyC => Some("C"),
            KeyCode::KeyD => Some("D"),
            KeyCode::KeyE => Some("E"),
            KeyCode::KeyF => Some("F"),
            KeyCode::KeyG => Some("G"),
            KeyCode::KeyH => Some("H"),
            KeyCode::KeyI => Some("I"),
            KeyCode::KeyJ => Some("J"),
            KeyCode::KeyK => Some("K"),
            KeyCode::KeyL => Some("L"),
            KeyCode::KeyM => Some("M"),
            KeyCode::KeyN => Some("N"),
            KeyCode::KeyO => Some("O"),
            KeyCode::KeyP => Some("P"),
            KeyCode::KeyQ => Some("Q"),
            KeyCode::KeyR => Some("R"),
            KeyCode::KeyS => Some("S"),
            KeyCode::KeyT => Some("T"),
            KeyCode::KeyU => Some("U"),
            KeyCode::KeyV => Some("V"),
            KeyCode::KeyW => Some("W"),
            KeyCode::KeyX => Some("X"),
            KeyCode::KeyY => Some("Y"),
            KeyCode::KeyZ => Some("Z"),
            KeyCode::Digit0 => Some("0"),
            KeyCode::Digit1 => Some("1"),
            KeyCode::Digit2 => Some("2"),
            KeyCode::Digit3 => Some("3"),
            KeyCode::Digit4 => Some("4"),
            KeyCode::Digit5 => Some("5"),
            KeyCode::Digit6 => Some("6"),
            KeyCode::Digit7 => Some("7"),
            KeyCode::Digit8 => Some("8"),
            KeyCode::Digit9 => Some("9"),
            KeyCode::F1 => Some("F1"),
            KeyCode::F2 => Some("F2"),
            KeyCode::F3 => Some("F3"),
            KeyCode::F4 => Some("F4"),
            KeyCode::F5 => Some("F5"),
            KeyCode::F6 => Some("F6"),
            KeyCode::F7 => Some("F7"),
            KeyCode::F8 => Some("F8"),
            KeyCode::F9 => Some("F9"),
            KeyCode::F10 => Some("F10"),
            KeyCode::F11 => Some("F11"),
            KeyCode::F12 => Some("F12"),
            KeyCode::F13 => Some("F13"),
            KeyCode::F14 => Some("F14"),
            KeyCode::F15 => Some("F15"),
            KeyCode::F16 => Some("F16"),
            KeyCode::F17 => Some("F17"),
            KeyCode::F18 => Some("F18"),
            KeyCode::F19 => Some("F19"),
            KeyCode::F20 => Some("F20"),
            KeyCode::F21 => Some("F21"),
            KeyCode::F22 => Some("F22"),
            KeyCode::F23 => Some("F23"),
            KeyCode::F24 => Some("F24"),
            _ => None,
        };
        if let Some(name) = name {
            return Some(name.to_string());
        }
    }

    match logical {
        WKey::Named(NamedKey::Escape) => Some("Esc".into()),
        WKey::Named(NamedKey::PrintScreen) => Some("PrintScreen".into()),
        WKey::Named(NamedKey::Insert) => Some("Insert".into()),
        WKey::Named(NamedKey::F13) => Some("F13".into()),
        WKey::Named(NamedKey::F14) => Some("F14".into()),
        WKey::Named(NamedKey::F15) => Some("F15".into()),
        WKey::Named(NamedKey::F16) => Some("F16".into()),
        WKey::Named(NamedKey::F17) => Some("F17".into()),
        WKey::Named(NamedKey::F18) => Some("F18".into()),
        WKey::Named(NamedKey::F19) => Some("F19".into()),
        WKey::Named(NamedKey::F20) => Some("F20".into()),
        WKey::Named(NamedKey::F21) => Some("F21".into()),
        WKey::Named(NamedKey::F22) => Some("F22".into()),
        WKey::Named(NamedKey::F23) => Some("F23".into()),
        WKey::Named(NamedKey::F24) => Some("F24".into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_ui_initializes_only_dx12() {
        let descriptor = GpuShared::instance_descriptor();
        assert_eq!(descriptor.backends, wgpu::Backends::DX12);
        assert_eq!(
            descriptor.backend_options.dx12.presentation_system,
            wgpu::Dx12SwapchainKind::DxgiFromVisual
        );
        assert!(wgpu::Instance::enabled_backend_features().contains(descriptor.backends));
    }

    #[test]
    fn recording_shortcuts_follow_the_current_phase() {
        use crate::record::RecordingPhase::*;
        use crate::ui::record::RecordCommand;
        use winit::keyboard::{Key, NamedKey};

        let space = Key::Named(NamedKey::Space);
        let escape = Key::Named(NamedKey::Escape);
        assert_eq!(
            record_shortcut(&space, Some(Ready)),
            Some(RecordCommand::Start)
        );
        assert_eq!(
            record_shortcut(&space, Some(Recording)),
            Some(RecordCommand::Pause)
        );
        assert_eq!(
            record_shortcut(&space, Some(Paused)),
            Some(RecordCommand::Resume)
        );
        assert_eq!(record_shortcut(&space, Some(Countdown)), None);
        for phase in [Ready, Countdown, Recording, Paused] {
            assert_eq!(
                record_shortcut(&escape, Some(phase)),
                Some(RecordCommand::Stop)
            );
        }
        assert_eq!(record_shortcut(&escape, Some(Finished)), None);
        assert_eq!(record_shortcut(&space, None), None);
    }

    #[test]
    fn delayed_repaint_keeps_earliest_deadline_without_spinning() {
        let mut deadlines = BTreeMap::new();
        let now = Instant::now();
        let key = WindowKey::RecordControl;
        let poll = Duration::from_millis(100);
        assert!(!schedule_repaint(&mut deadlines, key, now, Some(poll)));
        assert!(schedule_repaint(
            &mut deadlines,
            key,
            now,
            Some(Duration::ZERO)
        ));
        assert!(!schedule_repaint(
            &mut deadlines,
            key,
            now + poll / 2,
            Some(poll)
        ));
        assert_eq!(deadlines[&key], now + poll);
        assert!(!schedule_repaint(&mut deadlines, key, now, None));
        assert!(deadlines.is_empty());
    }

    #[test]
    fn default_launch_obeys_tray_onboarding_and_platform_policy() {
        let options = NativeOptions::from_args([]).unwrap();
        assert_eq!(options.initial_windows, None);
        let plan = |tray, first, manual_mac| {
            startup_plan(tray, options.initial_windows.as_deref(), first, manual_mac).windows
        };
        assert!(plan(true, false, false).is_empty());
        assert_eq!(plan(true, true, true), [WindowKey::Guide]);
        assert_eq!(plan(true, true, false), [WindowKey::Guide]);
        assert_eq!(plan(true, false, true), [WindowKey::Settings]);
        assert_eq!(plan(false, true, false), [WindowKey::Settings]);
    }

    #[test]
    fn honors_repeated_window_args_and_demo() {
        let options = NativeOptions::from_args([
            "--window".to_string(),
            "history".to_string(),
            "--window".to_string(),
            "history".to_string(),
            "--window".to_string(),
            "pin-2".to_string(),
            "--exit-when-empty".to_string(),
        ])
        .unwrap();
        assert_eq!(
            options.initial_windows,
            Some(vec![WindowKey::History, WindowKey::Pin(2)])
        );
        assert!(options.exit_when_empty);

        let demo = NativeOptions::from_args(["--demo".to_string()]).unwrap();
        assert_eq!(
            demo.initial_windows,
            Some(vec![
                WindowKey::Settings,
                WindowKey::History,
                WindowKey::Guide
            ])
        );
    }

    #[test]
    fn rejects_unknown_window_and_argument() {
        assert!(NativeOptions::from_args(["--window".to_string(), "nope".to_string()]).is_err());
        assert!(NativeOptions::from_args(["--wat".to_string()]).is_err());
        assert!(NativeOptions::from_args(["--window".to_string()]).is_err());
    }

    #[test]
    fn no_windows_wins_when_last() {
        let options =
            NativeOptions::from_args(["--demo".to_string(), "--no-windows".to_string()]).unwrap();
        assert_eq!(options.initial_windows, Some(Vec::new()));
    }

    #[test]
    fn tray_unavailable_opens_feedback_even_with_no_windows() {
        let options = NativeOptions::from_args(["--no-windows".to_string()]).unwrap();
        assert_eq!(options.initial_windows, Some(Vec::new()));

        // 无托盘 + --no-windows：必须打开设置（退出入口）并显示可见通知，
        // 不能没有任何窗口/反馈就常驻。
        let unavailable = startup_plan(false, options.initial_windows.as_deref(), true, true);
        assert!(unavailable.tray_feedback);
        assert_eq!(unavailable.windows, vec![WindowKey::Settings]);

        // 托盘正常时 --no-windows 仍然完全不建窗口。
        let idle = startup_plan(true, options.initial_windows.as_deref(), true, true);
        assert!(!idle.tray_feedback);
        assert!(idle.windows.is_empty());
    }

    #[test]
    fn tray_unavailable_keeps_requested_windows_without_duplicates() {
        let options = NativeOptions::from_args([
            "--window".to_string(),
            "settings".to_string(),
            "--window".to_string(),
            "history".to_string(),
        ])
        .unwrap();
        let plan = startup_plan(false, options.initial_windows.as_deref(), true, true);
        assert!(plan.tray_feedback);
        // 设置已由降级路径排在最前，随后才是指定窗口，且不重复。
        assert_eq!(plan.windows, vec![WindowKey::Settings, WindowKey::History]);
    }

    #[test]
    fn centering_handles_fractional_and_negative_monitors() {
        assert_eq!(
            centered_origin((0.0, 0.0), (1920.0, 1080.0), (960.0, 640.0)),
            (480.0, 220.0)
        );
        assert_eq!(
            centered_origin((-1920.0, 120.0), (1920.0, 1080.0), (1000.0, 700.0)),
            (-1460.0, 310.0)
        );
        assert_eq!(
            centered_origin((0.0, 0.0), (800.0, 600.0), (1000.0, 900.0)),
            (0.0, 0.0)
        );
    }

    #[test]
    fn toast_anchor_uses_bottom_right_margin() {
        assert_eq!(
            bottom_right_origin((0.0, 0.0), (1920.0, 1080.0), (320.0, 62.0), 32.0),
            (1568.0, 986.0)
        );
        // 负坐标显示器与过小的屏幕都不把窗口推到工作区外。
        assert_eq!(
            bottom_right_origin((-1920.0, 120.0), (1920.0, 1080.0), (320.0, 62.0), 32.0),
            (-352.0, 1106.0)
        );
        assert_eq!(
            bottom_right_origin((0.0, 0.0), (200.0, 50.0), (320.0, 62.0), 32.0),
            (32.0, 32.0)
        );
    }

    #[test]
    fn toast_anchor_uses_work_area_not_full_monitor() {
        // macOS 底部 Dock：工作区高 1008，提示底边应停在 1008 - 62 - 32。
        assert_eq!(
            bottom_right_origin((0.0, 0.0), (1920.0, 1008.0), (320.0, 62.0), 32.0),
            (1568.0, 914.0)
        );
        // 副屏顶部菜单栏：工作区从 y=25 开始，不是从 0 开始。
        assert_eq!(
            bottom_right_origin((-1920.0, 25.0), (1920.0, 1055.0), (320.0, 62.0), 32.0),
            (-352.0, 986.0)
        );
        // 展开全文后的高窗口仍保持底边贴住工作区。
        assert_eq!(
            bottom_right_origin((0.0, 0.0), (1920.0, 1008.0), (320.0, 180.0), 32.0),
            (1568.0, 796.0)
        );
    }

    #[test]
    fn capture_hide_keeps_windows_and_does_not_finish_onboarding() {
        // 抓取隐藏必须走 Hide，与窗口规格的 Destroy 关闭语义分离。
        for key in [
            WindowKey::Settings,
            WindowKey::Preview,
            WindowKey::History,
            WindowKey::Guide,
        ] {
            let disposal = disposal_for_capture_hide(key);
            assert_eq!(disposal, WindowDisposal::Hide);
            assert!(
                !disposal_finishes_onboarding(disposal, key),
                "capture hide must not finish onboarding for {key:?}"
            );
        }
        assert!(!disposal_finishes_onboarding(
            WindowDisposal::Destroy,
            WindowKey::QuickAccess
        ));
        assert_eq!(
            disposal_for_capture_hide(WindowKey::QuickAccess),
            WindowDisposal::Destroy
        );
        // 用户真实关闭帮助窗仍按规格销毁并记录引导完成；隐藏永远不记录。
        assert_eq!(
            WindowKey::Guide.spec().close_behavior,
            crate::ui::window::CloseBehavior::Destroy
        );
        assert!(disposal_finishes_onboarding(
            WindowDisposal::Destroy,
            WindowKey::Guide
        ));
        assert!(!disposal_finishes_onboarding(
            WindowDisposal::Hide,
            WindowKey::Guide
        ));
        assert!(!disposal_finishes_onboarding(
            WindowDisposal::Destroy,
            WindowKey::Preview
        ));
    }

    #[test]
    fn preview_export_writes_png_jpeg_and_webp_and_reports_failures() {
        use crate::capture::buffer::{accept_buffer, decode_png, RawBuffer};
        use crate::settings::ExportFormat;

        let frame = accept_buffer(RawBuffer::ready(
            16,
            12,
            vec![40u8; 16 * 12 * 4],
        ))
        .unwrap();
        let dir = std::env::temp_dir().join(format!(
            "cropmark-preview-save-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let png = dir.join("shot.png");
        write_preview_export(&png, &frame, ExportFormat::Png, 90).unwrap();
        assert_eq!(decode_png(&std::fs::read(&png).unwrap()).unwrap().rgba, frame.rgba);

        let jpeg = dir.join("shot.jpg");
        write_preview_export(&jpeg, &frame, ExportFormat::Jpeg, 75).unwrap();
        assert!(std::fs::read(&jpeg).unwrap().starts_with(&[0xFF, 0xD8]));

        let webp = dir.join("shot.webp");
        write_preview_export(&webp, &frame, ExportFormat::Webp, 75).unwrap();
        let bytes = std::fs::read(&webp).unwrap();
        assert!(bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP");

        let missing = dir.join("missing").join("shot.png");
        let error = write_preview_export(&missing, &frame, ExportFormat::Png, 90).unwrap_err();
        assert!(error.contains("无法保存到"), "got {error}");
        assert!(!missing.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_hidden_product_window_reveals_instead_of_recreating() {
        let mut manager = WindowManager::new();
        assert_eq!(
            manager.request_open(WindowKey::Guide),
            OpenAction::Create(WindowKey::Guide)
        );
        // hide_window 只标记隐藏并保留记录，不进入关闭/销毁流程。
        manager.hidden(WindowKey::Guide);
        assert!(manager.is_open(WindowKey::Guide));
        assert_eq!(
            manager.request_open(WindowKey::Guide),
            OpenAction::Reveal(WindowKey::Guide)
        );
    }

    #[test]
    fn idle_event_loop_enters_pure_wait_without_monitor_polling() {
        let now = Instant::now();
        assert_eq!(next_wait_deadline(None, None, None), None);
        let gpu = now + Duration::from_secs(5);
        let ocr = now + Duration::from_secs(60);
        let repaint = now + Duration::from_millis(100);
        assert_eq!(next_wait_deadline(None, Some(gpu), Some(ocr)), Some(gpu));
        assert_eq!(
            next_wait_deadline(Some(repaint), Some(gpu), Some(ocr)),
            Some(repaint)
        );
    }

    #[test]
    fn titlebar_theme_override_syncs_explicit_modes_and_defers_system() {
        assert_eq!(
            window_theme_override(ThemeMode::Light),
            Some(winit::window::Theme::Light)
        );
        assert_eq!(
            window_theme_override(ThemeMode::Dark),
            Some(winit::window::Theme::Dark)
        );
        assert_eq!(window_theme_override(ThemeMode::System), None);
    }

    #[test]
    fn preview_job_matches_view_rejects_closed_or_stale_generations() {
        assert!(preview_job_matches_view(true, Some(7), 7));
        assert!(!preview_job_matches_view(true, Some(8), 7));
        assert!(!preview_job_matches_view(false, Some(7), 7));
        assert!(!preview_job_matches_view(true, None, 7));
    }

    #[test]
    fn history_payload_sequence_rejects_stale_or_duplicate_snapshots() {
        assert!(should_apply_history_payload(0, 1));
        assert!(should_apply_history_payload(1, 2));
        assert!(!should_apply_history_payload(2, 2));
        assert!(!should_apply_history_payload(5, 3));
    }

    #[test]
    fn history_write_queue_drains_fifo_with_strictly_increasing_sequences() {
        let dir = std::env::temp_dir().join(format!(
            "cropmark-history-write-queue-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let frame = crate::capture::buffer::Frame {
            width: 2,
            height: 2,
            rgba: vec![200u8; 16],
            scale: 1.0,
        };
        let png = crate::capture::buffer::encode_png(&frame).unwrap();
        let entry = crate::history::record_frame(
            &dir,
            &frame,
            10,
            1_700_000_000_000,
            Some("region"),
            Some(&png),
        )
        .unwrap();
        let id = entry.id;

        let queue = Mutex::new(HistoryWriteQueue::default());
        {
            let mut guard = queue.lock().unwrap();
            guard.running = true;
            guard.pending.push_back(HistoryWriteTask {
                dir: dir.clone(),
                action: HistoryWriteAction::SetFavorite {
                    id: id.clone(),
                    favorite: true,
                },
            });
            guard.pending.push_back(HistoryWriteTask {
                dir: dir.clone(),
                action: HistoryWriteAction::SetFavorite {
                    id: id.clone(),
                    favorite: false,
                },
            });
            guard.pending.push_back(HistoryWriteTask {
                dir: dir.clone(),
                action: HistoryWriteAction::SetNote {
                    id: id.clone(),
                    note: "final note".to_owned(),
                },
            });
        }

        let mut emitted = Vec::new();
        drain_history_write_queue(&queue, |job| emitted.push(job));

        assert!(!queue.lock().unwrap().running);
        assert_eq!(emitted.len(), 3);
        let mut seqs = Vec::new();
        let mut favs = Vec::new();
        let mut notes = Vec::new();
        for job in emitted {
            let HistoryJob::Payload { seq, payload, .. } = job else {
                panic!("expected HistoryJob::Payload");
            };
            seqs.push(seq);
            favs.push(payload.entries[0].favorite);
            notes.push(payload.entries[0].note.clone());
        }
        assert_eq!(seqs, vec![1, 2, 3]);
        assert_eq!(favs, vec![true, false, false]);
        assert_eq!(notes, vec!["", "", "final note"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_target_monitor_centering_handles_cross_display_heterogeneous_dpi() {
        use crate::capture::geometry::MonitorGeom;

        // 1x 副屏位于 2x 主屏右侧（物理起点 3840,0，尺寸 1920x1080，scale=1.0）。
        let secondary_1x = MonitorGeom::from_physical("ext", 3840, 0, 1920, 1080, 1.0);
        let (px, py) = centered_physical_on_monitor(&secondary_1x, (960.0, 640.0));
        assert_eq!((px, py), (3840 + 480, 220));

        // 1.5x 副屏位于左侧（物理起点 -2880,0，尺寸 2880x1620，scale=1.5）。
        let left_hidpi = MonitorGeom::from_physical("left", -2880, 0, 2880, 1620, 1.5);
        // 逻辑宽 960 * 1.5 = 1440px，居中偏移 (2880 - 1440) / 2 = 720px -> -2160。
        // 逻辑高 640 * 1.5 = 960px，居中偏移 (1620 - 960) / 2 = 330px -> 330。
        assert_eq!(
            centered_physical_on_monitor(&left_hidpi, (960.0, 640.0)),
            (-2160, 330)
        );

        // macOS CG 顶原点逻辑居中（Retina 2x 屏 1440x900pt 位于 (1920, 0)）。
        let mac_retina = MonitorGeom::from_logical("mac-retina", 1920, 0, 1440, 900, 2.0);
        let (lx, ly) = centered_logical_on_monitor(&mac_retina, (960.0, 640.0));
        assert_eq!((lx, ly), (1920.0 + 240.0, 130.0));
    }

    #[test]
    fn product_window_predicate_matches_activatable_windows() {
        assert!(NativeApp::is_product_window(WindowKey::Preview));
        assert!(NativeApp::is_product_window(WindowKey::Hub));
        assert!(NativeApp::is_product_window(WindowKey::Settings));
        assert!(NativeApp::is_product_window(WindowKey::History));
        assert!(NativeApp::is_product_window(WindowKey::Guide));
        assert!(NativeApp::is_product_window(WindowKey::CaptureError));
        assert!(!NativeApp::is_product_window(WindowKey::Toast));
        assert!(!NativeApp::is_product_window(WindowKey::QuickAccess));
        assert!(!NativeApp::is_product_window(WindowKey::Scroll));
        assert!(!NativeApp::is_product_window(WindowKey::Pin(1)));
    }

    #[test]
    fn pin_capture_hide_isolates_user_hidden_pins_and_survives_repeated_hides() {
        let mut manager = WindowManager::new();
        let mut capture_hidden = HashSet::new();
        let all_keys = [
            WindowKey::Pin(1),
            WindowKey::Pin(2),
            WindowKey::Pin(3),
            WindowKey::Hub,
        ];
        // Pin(1) 和 Pin(3) 可见，Pin(2) 已被用户主动隐藏。
        manager.created(WindowKey::Pin(1));
        manager.created(WindowKey::Pin(2));
        manager.hidden(WindowKey::Pin(2));
        manager.created(WindowKey::Pin(3));
        manager.created(WindowKey::Hub);

        // 首次截前隐藏只收集当前可见的 Pin(1) 和 Pin(3)，不触碰已隐藏的 Pin(2) 与非贴图窗。
        let first = collect_visible_pins_for_capture_hide(all_keys, &manager);
        assert_eq!(first, vec![WindowKey::Pin(1), WindowKey::Pin(3)]);
        for key in first {
            manager.hidden(key);
            capture_hidden.insert(key);
        }

        // 延时倒计时结束后再次触发隐藏：不得清空先前记录的 capture_hidden。
        let second = collect_visible_pins_for_capture_hide(all_keys, &manager);
        assert!(second.is_empty());
        assert_eq!(capture_hidden.len(), 2);

        // 假设 Pin(3) 在截屏期间被销毁；恢复时仅还原存活且被本次截屏隐藏的 Pin(1)。
        let restored =
            take_capture_hidden_pins_to_restore(&mut capture_hidden, false, |key| {
                key != WindowKey::Pin(3)
            });
        assert_eq!(restored, vec![WindowKey::Pin(1)]);
        assert!(capture_hidden.is_empty());
        assert_eq!(manager.status(WindowKey::Pin(2)), Some(WindowStatus::Hidden));
    }

    #[test]
    fn pin_capture_hide_respects_user_hide_toggled_during_capture() {
        let keys = [WindowKey::Pin(1), WindowKey::Pin(2)];
        let mut manager = WindowManager::new();
        let mut capture_hidden = HashSet::new();
        for key in keys {
            manager.created(key);
        }

        // 1. 截屏开始隐藏当前可见的 Pin(1)、Pin(2)。
        for key in collect_visible_pins_for_capture_hide(keys, &manager) {
            manager.hidden(key);
            capture_hidden.insert(key);
        }
        assert_eq!(capture_hidden.len(), 2);

        // 2. 截屏进行中用户点击托盘「隐藏全部贴图」，置 pins_user_hidden = true。
        let (pins_user_hidden, _) = plan_toggle_all_pins(false, keys, &capture_hidden);
        assert!(pins_user_hidden);

        // 3. 截屏取消/结束：必须清空 capture_hidden，但因 pins_user_hidden 为 true 不得强行恢复贴图可见。
        let restored =
            take_capture_hidden_pins_to_restore(&mut capture_hidden, pins_user_hidden, |_| true);
        assert!(restored.is_empty());
        assert!(capture_hidden.is_empty());

        // 4. 随后用户再点「显示全部贴图」，此时 capture_hidden 已空，两张贴图均可恢复。
        let (hidden_after, shown) = plan_toggle_all_pins(pins_user_hidden, keys, &capture_hidden);
        assert!(!hidden_after);
        assert_eq!(shown, vec![WindowKey::Pin(1), WindowKey::Pin(2)]);

        // 5. 反向交错：截屏隐藏后用户先隐藏再恢复，截屏期间不提前显示，截屏结束后正常恢复。
        for key in keys {
            manager.created(key);
        }
        for key in collect_visible_pins_for_capture_hide(keys, &manager) {
            manager.hidden(key);
            capture_hidden.insert(key);
        }
        let (hidden_mid, _) = plan_toggle_all_pins(false, keys, &capture_hidden);
        assert!(hidden_mid);
        let (hidden_mid_off, premature) = plan_toggle_all_pins(hidden_mid, keys, &capture_hidden);
        assert!(!hidden_mid_off);
        assert!(premature.is_empty());
        let restored_end =
            take_capture_hidden_pins_to_restore(&mut capture_hidden, hidden_mid_off, |_| true);
        assert_eq!(restored_end, vec![WindowKey::Pin(1), WindowKey::Pin(2)]);
        assert!(capture_hidden.is_empty());
    }

    #[test]
    fn pin_resize_ignores_stale_creation_events_but_accepts_live_resizes() {
        let initial = PhysicalSize::new(591, 177);
        let default_size = PhysicalSize::new(2880, 1537);
        assert!(!pin_resize_is_current(default_size, initial));
        assert!(pin_resize_is_current(initial, initial));
        assert!(!pin_resize_is_current(initial, default_size));
        assert!(pin_resize_is_current(default_size, default_size));
        let minimized = PhysicalSize::new(0, 0);
        assert!(!pin_resize_is_current(minimized, minimized));
    }

    #[test]
    fn pin_menu_ignores_queued_blur_after_refocus_and_closes_on_real_blur() {
        assert!(!close_pin_menu_on_blur(false, false));
        assert!(!close_pin_menu_on_blur(true, true));
        assert!(close_pin_menu_on_blur(true, false));
    }

    #[test]
    fn pin_size_correction_snaps_back_collapsed_and_zoom_boundary_stretches() {
        // 折叠态 64×64 被 OS 拉伸至非 64×64 时必须触发回正。
        assert!(pin_size_needs_correction((64.0, 64.0), (120.0, 64.0)));
        assert!(pin_size_needs_correction((64.0, 64.0), (64.0, 90.0)));
        // 触及 MAX_ZOOM 边界 (1000×500) 后被单轴拉到 1200×500 时必须触发回正。
        assert!(pin_size_needs_correction((1000.0, 500.0), (1200.0, 500.0)));
        // DPI 取整带来的 ≤1.5px 误差不触发重复回正，避免抖动。
        assert!(!pin_size_needs_correction((64.0, 64.0), (64.5, 63.5)));
        assert!(!pin_size_needs_correction((1000.0, 500.0), (1001.0, 499.0)));
    }

    #[test]
    fn toggle_all_pins_is_isolated_from_capture_hidden_pins() {
        let keys = [WindowKey::Pin(1), WindowKey::Pin(2), WindowKey::Hub];
        let mut capture_hidden = HashSet::new();

        // 1. 用户主动隐藏全部贴图。
        let (hidden, targets) = plan_toggle_all_pins(false, keys, &capture_hidden);
        assert!(hidden);
        assert_eq!(targets, vec![WindowKey::Pin(1), WindowKey::Pin(2)]);

        // 2. 截屏期间某张贴图恰好也在 capture_hidden 中：用户点显示全部时不越权提前显示它。
        capture_hidden.insert(WindowKey::Pin(2));
        let (hidden_after, shown_targets) = plan_toggle_all_pins(true, keys, &capture_hidden);
        assert!(!hidden_after);
        assert_eq!(shown_targets, vec![WindowKey::Pin(1)]);

        // 3. 截屏结束后再恢复全部贴图，两张均可恢复。
        capture_hidden.clear();
        let (hidden_final, all_shown) = plan_toggle_all_pins(true, keys, &capture_hidden);
        assert!(!hidden_final);
        assert_eq!(all_shown, vec![WindowKey::Pin(1), WindowKey::Pin(2)]);
    }

    #[test]
    fn clamp_menu_origin_keeps_external_pin_menu_inside_work_area() {
        let work = (0.0, 0.0, 1920.0, 1080.0);
        assert_eq!(
            clamp_menu_origin((100.0, 100.0), (256.0, 460.0), work),
            (100.0, 100.0)
        );
        // 靠右下角极小贴图右键：自动拉回工作区内不裁切。
        assert_eq!(
            clamp_menu_origin((1900.0, 1060.0), (256.0, 460.0), work),
            (1920.0 - 256.0, 1080.0 - 460.0)
        );
        // 负坐标副屏同样准确钳制。
        let left_work = (-1920.0, 0.0, 1920.0, 1080.0);
        assert_eq!(
            clamp_menu_origin((-2000.0, -40.0), (256.0, 460.0), left_work),
            (-1920.0, 0.0)
        );
    }

    #[test]
    fn winit_hotkey_key_name_covers_print_screen_insert_f13_to_f24_and_ignores_modifiers() {
        use winit::keyboard::{Key as WKey, KeyCode, NamedKey, PhysicalKey};

        assert_eq!(
            winit_hotkey_key_name(
                &WKey::Named(NamedKey::PrintScreen),
                &PhysicalKey::Code(KeyCode::PrintScreen),
            )
            .as_deref(),
            Some("PrintScreen")
        );
        assert_eq!(
            winit_hotkey_key_name(
                &WKey::Named(NamedKey::Insert),
                &PhysicalKey::Code(KeyCode::Insert),
            )
            .as_deref(),
            Some("Insert")
        );
        assert_eq!(
            winit_hotkey_key_name(
                &WKey::Named(NamedKey::F13),
                &PhysicalKey::Code(KeyCode::F13),
            )
            .as_deref(),
            Some("F13")
        );
        assert_eq!(
            winit_hotkey_key_name(
                &WKey::Named(NamedKey::F24),
                &PhysicalKey::Code(KeyCode::F24),
            )
            .as_deref(),
            Some("F24")
        );
        assert_eq!(
            winit_hotkey_key_name(
                &WKey::Named(NamedKey::Super),
                &PhysicalKey::Code(KeyCode::SuperLeft),
            ),
            None,
            "pure modifier press must not complete hotkey recording"
        );
    }

    #[test]
    fn winit_hotkey_record_accepts_print_screen_on_release_for_windows_vk_snapshot() {
        use winit::event::ElementState;
        use winit::keyboard::{Key as WKey, KeyCode, NamedKey, PhysicalKey};

        // Windows 下 PrintScreen (VK_SNAPSHOT) 仅发 WM_KEYUP/WM_SYSKEYUP (Released)。
        assert_eq!(
            winit_hotkey_record_key_name(
                &WKey::Named(NamedKey::PrintScreen),
                &PhysicalKey::Code(KeyCode::PrintScreen),
                ElementState::Released,
                false,
            )
            .as_deref(),
            Some("PrintScreen")
        );
        assert_eq!(
            winit_hotkey_record_key_name(
                &WKey::Named(NamedKey::PrintScreen),
                &PhysicalKey::Code(KeyCode::PrintScreen),
                ElementState::Pressed,
                false,
            )
            .as_deref(),
            Some("PrintScreen")
        );
        assert_eq!(
            winit_hotkey_record_key_name(
                &WKey::Named(NamedKey::PrintScreen),
                &PhysicalKey::Code(KeyCode::PrintScreen),
                ElementState::Released,
                true,
            ),
            None
        );

        // 非 PrintScreen 按键仅在 Pressed 触发，释放不误录。
        assert_eq!(
            winit_hotkey_record_key_name(
                &WKey::Character("a".into()),
                &PhysicalKey::Code(KeyCode::KeyA),
                ElementState::Pressed,
                false,
            )
            .as_deref(),
            Some("A")
        );
        assert_eq!(
            winit_hotkey_record_key_name(
                &WKey::Character("a".into()),
                &PhysicalKey::Code(KeyCode::KeyA),
                ElementState::Released,
                false,
            ),
            None
        );
        assert_eq!(
            winit_hotkey_record_key_name(
                &WKey::Named(NamedKey::Insert),
                &PhysicalKey::Code(KeyCode::Insert),
                ElementState::Released,
                false,
            ),
            None
        );
        assert_eq!(
            winit_hotkey_record_key_name(
                &WKey::Named(NamedKey::Super),
                &PhysicalKey::Code(KeyCode::SuperLeft),
                ElementState::Released,
                false,
            ),
            None
        );
    }

    struct StaticFrameSource {
        monitor: crate::capture::geometry::MonitorGeom,
    }

    impl crate::record::FrameSource for StaticFrameSource {
        fn capture(
            &mut self,
        ) -> Result<crate::capture::buffer::Frame, crate::capture::error::CaptureError> {
            Ok(crate::capture::buffer::Frame {
                width: self.monitor.physical_width,
                height: self.monitor.physical_height,
                rgba: vec![0; (self.monitor.physical_width * self.monitor.physical_height * 4) as usize],
                scale: self.monitor.scale,
            })
        }

        fn monitor_geometry(&self) -> Option<crate::capture::geometry::MonitorGeom> {
            Some(self.monitor.clone())
        }
    }

    fn tray_menu_has_id(nodes: &[crate::system::menu::MenuNode], target_id: &str) -> bool {
        nodes.iter().any(|node| match node {
            crate::system::menu::MenuNode::Item(item) => item.id == target_id,
            crate::system::menu::MenuNode::Submenu(sub) => tray_menu_has_id(&sub.items, target_id),
            crate::system::menu::MenuNode::Separator => false,
        })
    }

    #[test]
    fn cancelling_ready_and_countdown_recording_resets_record_active_and_restores_idle_menu() {
        use crate::capture::{session, CaptureHost};
        use crate::record::{RecordConfig, RecordFormat, RecordRegion, RecordingPhase, RecordingSession};
        use crate::system::menu::{tray_menu, RECORDING_ID, RECORDING_STOP_ID};

        // 清空可能残留的全局录制会话。
        if let Some(prev) = session::take_recording_session(&CaptureHost) {
            prev.cancel();
        }

        let monitor =
            crate::capture::geometry::MonitorGeom::from_physical("test", 0, 0, 1280, 720, 1.0);
        let region = RecordRegion::new(100, 100, 320, 240);
        let config = RecordConfig {
            format: RecordFormat::Gif,
            fps: 10,
            max_duration_ms: 60_000,
            ..RecordConfig::default()
        };

        for enter_countdown in [false, true] {
            let recording = RecordingSession::start_ready_native(
                region,
                config,
                StaticFrameSource {
                    monitor: monitor.clone(),
                },
            )
            .expect("ready session starts");
            if enter_countdown {
                let status = recording.begin().expect("enters countdown");
                assert_eq!(status.phase, RecordingPhase::Countdown);
            } else {
                assert_eq!(recording.status().phase, RecordingPhase::Ready);
            }

            assert!(session::install_recording(&CaptureHost, recording));
            assert!(session::recording_active(&CaptureHost));

            let mut record_active = false;
            let mut state = MenuState {
                recording_enabled: true,
                ..MenuState::default()
            };

            // 模拟进入 Ready/Countdown 时 sync_record_view 打开录制态红点与「停止录屏」菜单。
            assert!(reconcile_tray_recording_state(
                &mut record_active,
                &mut state,
                session::recording_active(&CaptureHost),
            ));
            assert!(record_active);
            assert!(state.recording_active);
            let active_menu = tray_menu(&state);
            assert!(tray_menu_has_id(&active_menu, RECORDING_STOP_ID));
            assert!(!tray_menu_has_id(&active_menu, RECORDING_ID));

            // 幂等校验：状态未变时不重复刷新。
            assert!(!reconcile_tray_recording_state(
                &mut record_active,
                &mut state,
                session::recording_active(&CaptureHost),
            ));

            // 模拟 Esc / Cancel / CloseRequested / 托盘停止 取消 Ready 或 Countdown 会话。
            cancel_pre_capture_recording_session();
            assert!(!session::recording_active(&CaptureHost));

            assert!(reconcile_tray_recording_state(
                &mut record_active,
                &mut state,
                session::recording_active(&CaptureHost),
            ));
            assert!(!record_active);
            assert!(!state.recording_active);

            let idle_menu = tray_menu(&state);
            assert!(tray_menu_has_id(&idle_menu, RECORDING_ID));
            assert!(!tray_menu_has_id(&idle_menu, RECORDING_STOP_ID));
        }
    }

    #[test]
    fn reconcile_tray_recording_state_heals_drift_between_mirror_and_menu_state() {
        let mut record_active = false;
        let mut state = MenuState {
            recording_enabled: true,
            recording_active: true,
            ..MenuState::default()
        };
        assert!(reconcile_tray_recording_state(&mut record_active, &mut state, false));
        assert!(!record_active);
        assert!(!state.recording_active);
        assert!(!reconcile_tray_recording_state(&mut record_active, &mut state, false));
    }

    #[test]
    fn windows_gpu_fallback_plan_uses_dx12_warp_gl_and_never_vulkan() {
        let win = gpu_fallback_plan(true);
        assert_eq!(win.len(), 3);
        assert_eq!(win[0].backends, wgpu::Backends::DX12);
        assert!(!win[0].force_fallback_adapter);
        assert_eq!(win[1].backends, wgpu::Backends::DX12);
        assert!(win[1].force_fallback_adapter);
        assert_eq!(win[2].backends, wgpu::Backends::GL);
        assert!(win.iter().all(|step| !step.backends.contains(wgpu::Backends::VULKAN)));
    }

    #[test]
    fn pick_alpha_mode_prefers_premultiplied_then_postmultiplied_then_auto() {
        use wgpu::CompositeAlphaMode::*;
        assert_eq!(
            pick_alpha_mode(true, &[Opaque, PostMultiplied, PreMultiplied]),
            PreMultiplied
        );
        assert_eq!(
            pick_alpha_mode(true, &[Opaque, PostMultiplied]),
            PostMultiplied
        );
        assert_eq!(pick_alpha_mode(true, &[Opaque]), Auto);
        assert_eq!(
            pick_alpha_mode(false, &[Auto, Opaque, PreMultiplied]),
            Opaque
        );
        assert_eq!(pick_alpha_mode(false, &[PreMultiplied, PostMultiplied]), Auto);
    }

    #[test]
    fn effective_pins_hidden_treats_individually_or_group_hidden_all_pins_as_hidden() {
        let keys = [WindowKey::Pin(1), WindowKey::Pin(2), WindowKey::Hub];
        let mut hidden_pins = BTreeSet::new();
        let mut capture_hidden = HashSet::new();

        // 均可见 -> false，点击「隐藏全部」应执行隐藏。
        assert!(!effective_pins_hidden(false, keys, &hidden_pins, &capture_hidden));

        // 仅隐藏单张 -> false，仍有一张可见。
        hidden_pins.insert(WindowKey::Pin(1));
        assert!(!effective_pins_hidden(false, keys, &hidden_pins, &capture_hidden));

        // 全部贴图均经单条/按组隐藏 -> true，点击主中心「显示全部」应一次全部显示。
        hidden_pins.insert(WindowKey::Pin(2));
        assert!(effective_pins_hidden(false, keys, &hidden_pins, &capture_hidden));
        let (next_hidden, targets) = plan_toggle_all_pins(
            effective_pins_hidden(false, keys, &hidden_pins, &capture_hidden),
            keys,
            &capture_hidden,
        );
        assert!(!next_hidden);
        assert_eq!(targets, vec![WindowKey::Pin(1), WindowKey::Pin(2)]);

        // 截屏自动隐藏的贴图与用户隐藏严格隔离：仅在 capture_hidden 中不算用户隐藏。
        hidden_pins.clear();
        capture_hidden.insert(WindowKey::Pin(1));
        capture_hidden.insert(WindowKey::Pin(2));
        assert!(!effective_pins_hidden(false, keys, &hidden_pins, &capture_hidden));
    }

    #[test]
    fn history_ocr_manual_rebuild_survives_stale_cancel_and_waits_for_disk_reset() {
        let mut state = HistoryOcrIndexerState::default();
        let t0 = Instant::now();

        // 1. 正在运行的旧代际后台索引任务。
        state.schedule(true, t0, Duration::ZERO);
        let (old_gen, old_cancel) = state.try_start(true, t0, false).expect("start old step");
        assert!(!old_cancel.load(Ordering::Acquire));

        // 2. 运行中点击手动「补建文字索引」：旧取消标志置位、代际递增、进入等待落盘态。
        let rebuild_gen = state.begin_manual_rebuild();
        assert_ne!(rebuild_gen, old_gen);
        assert!(old_cancel.load(Ordering::Acquire));
        assert!(state.manual_rebuild);
        assert!(state.rebuild_resetting);
        // 落盘未完成前不允许提前调度或启动。
        state.schedule(true, t0, Duration::ZERO);
        assert!(state.next_at.is_none());

        // 3. 场景 A：落盘先完成，此时旧线程尚未退出，不能并发启动，等待旧线程结束。
        assert!(state.on_rebuild_prepared(rebuild_gen, true, t0, Duration::from_millis(200)));
        assert!(!state.rebuild_resetting);
        assert!(state.next_at.is_none(), "must wait for old worker exit");

        // 4. 旧线程回报 Stopped：代际不匹配，不得清空 manual_rebuild，且自动补排新调度。
        let action = state.on_step(
            HistoryOcrStep {
                generation: old_gen,
                kind: HistoryOcrStepKind::Stopped,
            },
            false,
            t0,
        );
        assert_eq!(
            action,
            HistoryOcrStepAction::Stale {
                reschedule_rebuild: true
            }
        );
        assert!(state.manual_rebuild);
        assert!(state.next_at.is_some());

        // 5. 新代际启动并正常完成 IdleComplete -> 返回 manual_rebuild_completed = true。
        let t1 = t0 + Duration::from_millis(250);
        let (active_gen, _) = state.try_start(false, t1, false).expect("start rebuild step");
        assert_eq!(active_gen, rebuild_gen);
        let done = state.on_step(
            HistoryOcrStep {
                generation: active_gen,
                kind: HistoryOcrStepKind::IdleComplete,
            },
            false,
            t1,
        );
        assert_eq!(
            done,
            HistoryOcrStepAction::IdleComplete {
                manual_rebuild_completed: true
            }
        );
        assert!(!state.manual_rebuild);

        // 6. 场景 B：若旧线程先退出，之后落盘才完成，也不应提前启动且最终正常调度。
        state.schedule(true, t1, Duration::ZERO);
        let (gen_b_old, _) = state.try_start(true, t1, false).expect("start b old");
        let gen_b_new = state.begin_manual_rebuild();
        let stale_early = state.on_step(
            HistoryOcrStep {
                generation: gen_b_old,
                kind: HistoryOcrStepKind::Stopped,
            },
            true,
            t1,
        );
        assert_eq!(
            stale_early,
            HistoryOcrStepAction::Stale {
                reschedule_rebuild: false
            }
        );
        assert!(state.manual_rebuild);
        assert!(state.next_at.is_none(), "still waiting for disk reset");
        assert!(state.on_rebuild_prepared(gen_b_new, true, t1, Duration::from_millis(200)));
        assert!(state.next_at.is_some());

        // 7. 若中途被 cancel（例如截屏/清空索引），过期 OcrRebuildPrepared 被忽略。
        let gen_c = state.begin_manual_rebuild();
        state.cancel();
        assert!(!state.on_rebuild_prepared(gen_c, true, t1, Duration::from_millis(200)));
        assert!(!state.manual_rebuild);
        assert!(state.next_at.is_none());
    }
}
