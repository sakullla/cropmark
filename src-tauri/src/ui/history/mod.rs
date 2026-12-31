//! 原生历史素材画廊（R5）。
//!
//! 顶栏搜索与胶囊筛选、自适应多列缩略图网格画廊（悬停快捷条）、选中展开的右侧大图
//! 详情抽屉（内联备注、元信息、复制/贴图/再编辑/保存/删除）、方向键导航与撤销条都在
//! 本视图完成；磁盘语义仍由 [`crate::history`] 保证，视图只负责展示与把用户动作转成
//! [`HistoryCommand`]。
//!
//! 索引与缩略图的读取在单独线程执行：首帧先显示加载态，索引回来后整表重绘；缩略图按
//! 滚动视口（含前后预取缓冲）按需请求，并用有界 64 条 LRU 纹理缓存控制 GPU 显存占用，
//! 同时缓存筛选排序结果以避免每帧重复遍历与克隆。

mod time;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use egui::{
    vec2, Align, Color32, CornerRadius, Frame, Id, Key, Layout, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, TextEdit, Ui, Vec2,
};

use crate::capture::buffer::{decode_png, Frame as CaptureFrame};
use crate::history::{
    self, HistoryEntryView, HistoryListPayload, PendingUndoPayload, NOTE_MAX_CHARS,
};
use crate::i18n;
use crate::settings::StoredSettings;
use crate::ui::design::{self, BadgeTone};
use crate::ui::theme::Palette;

/// 结果反馈与旧壳共享的自动隐藏时长。
const STATUS_HIDE: Duration = Duration::from_millis(3_600);
/// 缩略图 GPU 纹理缓存上限（有界 LRU，避免长期浏览 200 条历史导致显存只增不减）。
pub const THUMB_CACHE_CAPACITY: usize = 64;

const GRID_GAP: f32 = 12.0;
const MIN_CARD_WIDTH: f32 = 186.0;
const MAX_GRID_COLUMNS: usize = 5;
const CARD_FOOTER_HEIGHT: f32 = 52.0;
const GROUP_HEADER_HEIGHT: f32 = 30.0;
const VIEWPORT_PREFETCH: f32 = 240.0;

/// 时间范围筛选。`All` 不筛选。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeRange {
    #[default]
    All,
    Today,
    SevenDays,
    ThirtyDays,
}

impl TimeRange {
    fn key(self) -> &'static str {
        match self {
            Self::All => "history.filter.any_time",
            Self::Today => "history.filter.time_today",
            Self::SevenDays => "history.filter.time_7d",
            Self::ThirtyDays => "history.filter.time_30d",
        }
    }
}

/// 采集模式筛选；未知/缺失模式只在 `All` 中出现。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModeFilter {
    #[default]
    All,
    Region,
    Window,
    Fullscreen,
    Long,
}

impl ModeFilter {
    fn key(self) -> &'static str {
        match self {
            Self::All => "history.filter.any_mode",
            Self::Region => "history.filter.mode_region",
            Self::Window => "history.filter.mode_window",
            Self::Fullscreen => "history.filter.mode_fullscreen",
            Self::Long => "history.filter.mode_long",
        }
    }

    fn token(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Region => Some("region"),
            Self::Window => Some("window"),
            Self::Fullscreen => Some("fullscreen"),
            Self::Long => Some("long"),
        }
    }
}

/// 视图发给运行时的副作用。运行时负责磁盘、剪贴板、导出与窗口；
/// 视图不直接持有 `AppHandle`，kittest 也不需要文件系统。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryCommand {
    Copy { id: String },
    CopyFile { id: String },
    DragOut { id: String },
    Save { id: String },
    QuickSave { id: String },
    OpenFile { id: String },
    RevealFile { id: String },
    Pin { id: String },
    PinBatch { ids: Vec<String> },
    ExportBatch { ids: Vec<String> },
    Reedit { id: String },
    Ocr { id: String },
    CopyOcrText { text: String },
    Qr { id: String },
    SetFavorite { id: String, favorite: bool },
    SetFavoriteBatch { ids: Vec<String>, favorite: bool },
    SetNote { id: String, note: String },
    Delete { id: String },
    DeleteBatch { ids: Vec<String> },
    CleanupOrphans,
    RebuildOcrIndex,
    ClearOcrIndex,
    Clear,
    Undo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryOutcome {
    Capture,
    None,
    Commands(Vec<HistoryCommand>),
    Close,
}

impl HistoryOutcome {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfirmKind {
    Delete,
    DeleteBatch,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Confirm {
    kind: ConfirmKind,
    id: Option<String>,
    ids: Vec<String>,
}

struct Status {
    text: String,
    error: bool,
    until: Option<Instant>,
}

#[derive(Clone)]
enum ThumbSlot {
    Pending,
    Ready(egui::TextureHandle),
    Missing,
}

struct ThumbEntry {
    slot: ThumbSlot,
    last_used: u64,
}

/// 有界 LRU 缩略图缓存：仅 `Ready` 纹理计入显存预算，超出上限时优先淘汰最久未访问的条目。
struct ThumbCache {
    entries: HashMap<String, ThumbEntry>,
    tick: u64,
    capacity: usize,
}

impl ThumbCache {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            tick: 0,
            capacity: capacity.max(1),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn contains_key(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    fn get_and_touch(&mut self, id: &str) -> Option<ThumbSlot> {
        let next_tick = self.tick.wrapping_add(1);
        let entry = self.entries.get_mut(id)?;
        if matches!(entry.slot, ThumbSlot::Ready(_)) {
            self.tick = next_tick;
            entry.last_used = next_tick;
        }
        Some(entry.slot.clone())
    }

    fn insert_pending(&mut self, id: String) {
        let tick = self.next_tick();
        self.entries.insert(
            id,
            ThumbEntry {
                slot: ThumbSlot::Pending,
                last_used: tick,
            },
        );
    }

    fn insert_ready(&mut self, id: String, texture: egui::TextureHandle, pinned: Option<&str>) {
        let tick = self.next_tick();
        self.entries.insert(
            id,
            ThumbEntry {
                slot: ThumbSlot::Ready(texture),
                last_used: tick,
            },
        );
        self.evict_lru(pinned);
    }

    fn mark_missing(&mut self, id: &str) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.slot = ThumbSlot::Missing;
        }
    }

    fn evict_lru(&mut self, pinned: Option<&str>) {
        loop {
            let ready_count = self
                .entries
                .values()
                .filter(|entry| matches!(entry.slot, ThumbSlot::Ready(_)))
                .count();
            if ready_count <= self.capacity {
                break;
            }
            let victim = self
                .entries
                .iter()
                .filter(|(key, entry)| {
                    matches!(entry.slot, ThumbSlot::Ready(_)) && Some(key.as_str()) != pinned
                })
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
                .or_else(|| {
                    self.entries
                        .iter()
                        .filter(|(_, entry)| matches!(entry.slot, ThumbSlot::Ready(_)))
                        .min_by_key(|(_, entry)| entry.last_used)
                        .map(|(key, _)| key.clone())
                });
            let Some(victim) = victim else {
                break;
            };
            self.entries.remove(&victim);
        }
    }

    fn retain_ids(&mut self, valid: &HashSet<&str>) {
        self.entries.retain(|id, _| valid.contains(id.as_str()));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FilterCacheKey {
    entries_version: u64,
    entries_len: usize,
    tools_enabled: bool,
    time_range: TimeRange,
    mode_filter: ModeFilter,
    favorites_only: bool,
    note_query: String,
    time_bucket: i64,
    language: i18n::Language,
}

type GalleryGroup = (&'static str, Vec<usize>);

#[derive(Default)]
struct FilteredCache {
    key: Option<FilterCacheKey>,
    indices: Vec<usize>,
    groups: Arc<Vec<GalleryGroup>>,
    reset_scroll: bool,
}

enum IoRequest {
    Load { dir: PathBuf, limit: u32 },
    Thumb { dir: PathBuf, id: String },
    Full { dir: PathBuf, id: String },
}

enum IoResponse {
    Loaded {
        payload: Box<HistoryListPayload>,
        stats: history::HistoryDiskStats,
    },
    Thumb {
        id: String,
        frame: Result<CaptureFrame, String>,
    },
    Full {
        id: String,
        frame: Result<CaptureFrame, String>,
    },
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// 单线程 IO 服务：索引、缩略图与详情原图按请求顺序读取，结果回到 UI 线程再建纹理。
/// 接入 EventLoopProxy 唤醒回调后由 IO 线程精准唤醒 UI，取消 50ms 盲轮询。
struct IoService {
    requests: Sender<IoRequest>,
    responses: Receiver<IoResponse>,
    loading: bool,
    requested_thumbs: HashSet<String>,
    requested_full: Option<String>,
}

impl IoService {
    fn start_with_waker(waker: Arc<Mutex<Option<WakeCallback>>>) -> Option<Self> {
        let (requests, request_rx) = mpsc::channel::<IoRequest>();
        let (response_tx, responses) = mpsc::channel::<IoResponse>();
        let notify = move || {
            let callback = waker
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().cloned());
            if let Some(wake) = callback {
                wake();
            }
        };
        std::thread::Builder::new()
            .name("cropmark-history-io".to_owned())
            .spawn(move || {
                for request in request_rx {
                    match request {
                        IoRequest::Load { dir, limit } => {
                            let _ = history::prune_to_limit(&dir, limit);
                            let payload = history::list_payload(&dir);
                            let stats = history::disk_usage(&dir);
                            if response_tx
                                .send(IoResponse::Loaded {
                                    payload: Box::new(payload),
                                    stats,
                                })
                                .is_err()
                            {
                                break;
                            }
                            notify();
                        }
                        IoRequest::Thumb { dir, id } => {
                            let frame = history::read_thumbnail(&dir, &id).and_then(|bytes| {
                                decode_png(&bytes).map_err(|error| error.user_message())
                            });
                            if response_tx.send(IoResponse::Thumb { id, frame }).is_err() {
                                break;
                            }
                            notify();
                        }
                        IoRequest::Full { dir, id } => {
                            let frame = history::load_entry_frame(&dir, &id);
                            if response_tx.send(IoResponse::Full { id, frame }).is_err() {
                                break;
                            }
                            notify();
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            requests,
            responses,
            loading: false,
            requested_thumbs: HashSet::new(),
            requested_full: None,
        })
    }

    fn clear_pending_thumbs(&mut self) {
        self.requested_thumbs.clear();
    }

    fn clear_pending_full(&mut self) {
        self.requested_full = None;
    }

    fn request_load(&mut self, dir: PathBuf, limit: u32) {
        if self.loading {
            return;
        }
        if self.requests.send(IoRequest::Load { dir, limit }).is_ok() {
            self.loading = true;
        }
    }

    fn request_thumb(&mut self, dir: PathBuf, id: String) {
        if !self.requested_thumbs.insert(id.clone()) {
            return;
        }
        if self
            .requests
            .send(IoRequest::Thumb {
                dir,
                id: id.clone(),
            })
            .is_err()
        {
            // 线程已退出：允许下一次重试。
            self.requested_thumbs.remove(&id);
        }
    }

    fn request_full(&mut self, dir: PathBuf, id: String) {
        if self.requested_full.as_deref() == Some(id.as_str()) {
            return;
        }
        if self
            .requests
            .send(IoRequest::Full {
                dir,
                id: id.clone(),
            })
            .is_ok()
        {
            self.requested_full = Some(id);
        }
    }

    fn poll(&mut self) -> Vec<IoResponse> {
        let mut responses = Vec::new();
        while let Ok(response) = self.responses.try_recv() {
            match &response {
                IoResponse::Loaded { .. } => self.loading = false,
                IoResponse::Thumb { id, .. } => {
                    self.requested_thumbs.remove(id);
                }
                IoResponse::Full { id, .. } => {
                    if self.requested_full.as_deref() == Some(id.as_str()) {
                        self.requested_full = None;
                    }
                }
            }
            responses.push(response);
        }
        responses
    }
}

/// 历史画廊状态。`entries` 是磁盘索引的当前快照；筛选、备注草稿与撤销条
/// 都只存在于视图里，不写回索引。
pub struct HistoryView {
    pub entries: Vec<HistoryEntryView>,
    pub disk_stats: history::HistoryDiskStats,
    pub notice: Option<String>,
    pub pending_undo: Option<PendingUndoPayload>,
    pub time_range: TimeRange,
    pub mode_filter: ModeFilter,
    pub favorites_only: bool,
    pub note_query: String,
    pub tools_enabled: bool,
    pub loading: bool,
    pub load_error: Option<String>,
    pub selected: Option<String>,
    /// R7: 多选集合（复选框 / Ctrl+Click / Shift+Click），筛选变化自动清理不可见项。
    pub selected_ids: HashSet<String>,
    selection_anchor: Option<String>,
    selected_card_id: Option<(String, Id)>,
    pub focused: Option<Id>,
    had_text_edit_focus: bool,
    focus_search: bool,
    scroll_to_selected: bool,
    last_columns: usize,
    pub(crate) list_view: bool,
    entries_version: u64,
    filtered_cache: FilteredCache,
    limit: u32,
    dir: PathBuf,
    io: Option<IoService>,
    io_waker: Arc<Mutex<Option<WakeCallback>>>,
    loaded: bool,
    reload_requested: bool,
    confirm: Option<Confirm>,
    confirm_focus: bool,
    note_drafts: HashMap<String, String>,
    /// R8: 备注输入框跨帧 IME 组合态，防止中文选词按 Enter 提前失焦提交。
    note_ime_composing: bool,
    /// 记录当前处于 IME 组合态的历史条目 ID，切换条目或取消选中时立即复位。
    note_ime_entry: Option<String>,
    thumbs: ThumbCache,
    /// R7/R11: 单槽位全分辨率原图纹理，仅在 QuickLook 大图预览打开时加载，关闭浮层、切走条目或切离历史页立即释放。
    detail_full: Option<(String, ThumbSlot)>,
    /// R11: Space 触发的大图快速预览浮层开关。
    pub quicklook_open: bool,
    requested_thumb_ids: HashSet<String>,
    requested_full_ids: HashSet<String>,
    /// 原生文件拖出手柄拖拽起点与触发标记（R2）。
    drag_out_origin: Option<(String, egui::Pos2)>,
    drag_out_triggered: bool,
    status: Option<Status>,
    dirty: bool,
}

impl HistoryView {
    /// 生产构造：索引与缩略图从本机历史目录异步加载。
    pub fn new(settings: &StoredSettings) -> Self {
        let dir = history::history_dir();
        let io_waker: Arc<Mutex<Option<WakeCallback>>> = Arc::new(Mutex::new(None));
        let io = IoService::start_with_waker(Arc::clone(&io_waker));
        let mut view = Self {
            entries: Vec::new(),
            disk_stats: history::HistoryDiskStats::default(),
            notice: None,
            pending_undo: None,
            time_range: TimeRange::All,
            mode_filter: ModeFilter::All,
            favorites_only: false,
            note_query: String::new(),
            tools_enabled: true,
            loading: io.is_some(),
            load_error: None,
            selected: None,
            selected_ids: HashSet::new(),
            selection_anchor: None,
            selected_card_id: None,
            focused: None,
            had_text_edit_focus: false,
            focus_search: false,
            scroll_to_selected: false,
            last_columns: 1,
            list_view: false,
            entries_version: 0,
            filtered_cache: FilteredCache::default(),
            limit: settings.history.limit,
            dir,
            io,
            io_waker,
            loaded: false,
            reload_requested: false,
            confirm: None,
            confirm_focus: false,
            note_drafts: HashMap::new(),
            note_ime_composing: false,
            note_ime_entry: None,
            thumbs: ThumbCache::new(THUMB_CACHE_CAPACITY),
            detail_full: None,
            quicklook_open: false,
            requested_thumb_ids: HashSet::new(),
            requested_full_ids: HashSet::new(),
            drag_out_origin: None,
            drag_out_triggered: false,
            status: None,
            dirty: false,
        };
        // 线程创建失败（极端资源不足）时退化为同步加载，窗口仍可用。
        if view.io.is_none() {
            view.loading = true;
            let stats = history::disk_usage(&view.dir);
            view.apply_payload(history::list_payload(&view.dir));
            view.disk_stats = stats;
        }
        view
    }

    /// 测试/嵌入用构造：直接注入一份列表快照，不触碰磁盘。
    pub fn from_payload(payload: HistoryListPayload, limit: u32) -> Self {
        let mut view = Self {
            entries: Vec::new(),
            disk_stats: history::HistoryDiskStats::default(),
            notice: None,
            pending_undo: None,
            time_range: TimeRange::All,
            mode_filter: ModeFilter::All,
            favorites_only: false,
            note_query: String::new(),
            tools_enabled: payload.tools_enabled,
            loading: false,
            load_error: None,
            selected: None,
            selected_ids: HashSet::new(),
            selection_anchor: None,
            selected_card_id: None,
            focused: None,
            had_text_edit_focus: false,
            focus_search: false,
            scroll_to_selected: false,
            last_columns: 1,
            list_view: false,
            entries_version: 0,
            filtered_cache: FilteredCache::default(),
            limit,
            dir: PathBuf::new(),
            io: None,
            io_waker: Arc::new(Mutex::new(None)),
            loaded: true,
            reload_requested: false,
            confirm: None,
            confirm_focus: false,
            note_drafts: HashMap::new(),
            note_ime_composing: false,
            note_ime_entry: None,
            thumbs: ThumbCache::new(THUMB_CACHE_CAPACITY),
            detail_full: None,
            quicklook_open: false,
            requested_thumb_ids: HashSet::new(),
            requested_full_ids: HashSet::new(),
            drag_out_origin: None,
            drag_out_triggered: false,
            status: None,
            dirty: false,
        };
        view.apply_payload(payload);
        view
    }

    pub fn sync(&mut self, settings: &StoredSettings) {
        if self.limit != settings.history.limit {
            self.limit = settings.history.limit;
            self.request_reload();
        }
        // 语言/主题变化后静态文案每帧从 i18n 解析；这里只需触发一次重绘。
        self.dirty = true;
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// 切离历史页签或关闭主中心时主动释放所有缩略图与详情原图 GPU 纹理，下次按需加载。
    #[allow(dead_code)]
    pub fn release_thumbnails(&mut self) {
        self.quicklook_open = false;
        self.thumbs.clear();
        self.detail_full = None;
        self.requested_thumb_ids.clear();
        self.requested_full_ids.clear();
        self.dirty = true;
    }

    pub fn apply_payload(&mut self, payload: HistoryListPayload) {
        self.entries = payload.entries;
        self.entries_version = self.entries_version.wrapping_add(1);
        let entry_bytes: u64 = self
            .entries
            .iter()
            .filter_map(|e| e.file_size)
            .sum();
        self.disk_stats.entry_count = self.entries.len();
        self.disk_stats.indexed_count = self.entries.iter().filter(|e| e.ocr_indexed).count();
        if self.disk_stats.total_bytes == 0 || self.entries.is_empty() {
            self.disk_stats.total_bytes = entry_bytes;
        }
        let current: HashSet<_> = self.entries.iter().map(|entry| entry.id.as_str()).collect();
        self.thumbs.retain_ids(&current);
        self.requested_thumb_ids
            .retain(|id| current.contains(id.as_str()));
        self.selected_ids.retain(|id| current.contains(id.as_str()));
        if self
            .selection_anchor
            .as_ref()
            .is_some_and(|id| !current.contains(id.as_str()))
        {
            self.selection_anchor = None;
        }
        self.notice = payload.notice;
        self.pending_undo = payload.pending_undo;
        self.tools_enabled = payload.tools_enabled;
        self.loading = false;
        self.load_error = None;
        self.loaded = true;
        // 已保存的备注与草稿一致时丢弃草稿，避免重建后显示旧值。
        self.note_drafts.retain(|id, draft| {
            self.entries
                .iter()
                .find(|entry| &entry.id == id)
                .is_some_and(|entry| entry.note != *draft)
        });
        if self
            .selected
            .as_ref()
            .is_some_and(|id| !self.entries.iter().any(|entry| &entry.id == id))
        {
            self.selected = None;
        }
        self.reconcile_detail_full();
        self.dirty = true;
    }

    /// 请求后台重新读取索引（窗口唤回、重新聚焦、切页或上限变化）。
    pub fn request_reload(&mut self) {
        if self.io.is_some() {
            self.loading = true;
            self.reload_requested = true;
            self.dirty = true;
        } else if !self.dir.as_os_str().is_empty() {
            self.apply_payload(history::list_payload(&self.dir));
        }
    }

    pub fn set_disk_stats(&mut self, stats: history::HistoryDiskStats) {
        if self.disk_stats != stats {
            self.disk_stats = stats;
            self.dirty = true;
        }
    }

    pub fn set_status_key(&mut self, key: &str) {
        self.set_status_text(i18n::t(key), false);
    }

    pub fn set_status_text(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        if text.trim().is_empty() {
            return;
        }
        self.status = Some(Status {
            text,
            error,
            until: (!error).then(|| Instant::now() + STATUS_HIDE),
        });
        self.dirty = true;
    }

    pub fn set_error(&mut self, text: impl Into<String>) {
        self.set_status_text(text, true);
    }

    /// 安装事件循环精准唤醒回调，IO 完成后立即通知重绘而不再做 50ms 盲轮询。
    pub fn set_wake_callback(&mut self, callback: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.io_waker.lock() {
            *guard = Some(callback);
        }
    }

    fn reconcile_note_ime(&mut self) {
        if !self.tools_enabled
            || self.selected.is_none()
            || self.selected.as_deref() != self.note_ime_entry.as_deref()
        {
            self.note_ime_composing = false;
            self.note_ime_entry = None;
        }
    }

    fn has_wake_callback(&self) -> bool {
        self.io_waker
            .lock()
            .ok()
            .is_some_and(|guard| guard.is_some())
    }

    /// 切离历史页或窗口闲置时主动释放缩略图与详情原图 GPU 纹理，回到历史页后按需透明重载。
    pub fn release_textures(&mut self) {
        self.quicklook_open = false;
        self.thumbs.clear();
        self.detail_full = None;
        self.requested_thumb_ids.clear();
        self.requested_full_ids.clear();
        if let Some(io) = self.io.as_mut() {
            io.clear_pending_thumbs();
            io.clear_pending_full();
        }
    }

    /// 关闭 QuickLook 大图浮层并立即释放全分辨率 GPU 纹理（R11）。
    pub fn close_quicklook(&mut self) {
        self.quicklook_open = false;
        self.release_detail_full();
        self.dirty = true;
    }

    fn release_detail_full(&mut self) {
        self.detail_full = None;
        if let Some(io) = self.io.as_mut() {
            io.clear_pending_full();
        }
    }

    fn reconcile_detail_full(&mut self) {
        let keep = self
            .quicklook_open
            .then_some(self.selected.as_deref())
            .flatten();
        if self.selected.is_none() {
            self.quicklook_open = false;
        }
        if self
            .detail_full
            .as_ref()
            .is_some_and(|(id, _)| Some(id.as_str()) != keep)
        {
            self.release_detail_full();
        }
    }

    fn prune_invisible_selected_ids(&mut self) {
        if self.selected_ids.is_empty() {
            return;
        }
        let visible: HashSet<&str> = self
            .filtered_cache
            .indices
            .iter()
            .map(|&idx| self.entries[idx].id.as_str())
            .collect();
        self.selected_ids.retain(|id| visible.contains(id.as_str()));
        if self
            .selection_anchor
            .as_deref()
            .is_some_and(|id| !visible.contains(id))
        {
            self.selection_anchor = None;
        }
    }

    fn ensure_detail_full(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx) else {
            return;
        };
        if entry.image_missing {
            return;
        }
        if self
            .detail_full
            .as_ref()
            .is_some_and(|(id, _)| id == &entry.id)
        {
            return;
        }
        let id = entry.id.clone();
        self.requested_full_ids.insert(id.clone());
        if let Some(io) = self.io.as_mut() {
            io.request_full(self.dir.clone(), id.clone());
            self.detail_full = Some((id, ThumbSlot::Pending));
        }
    }

    /// 离线视觉验收（`--render-ui`）注入样例缩略图纹理，避免依赖真实历史目录。
    pub fn inject_sample_thumb(
        &mut self,
        ctx: &egui::Context,
        id: &str,
        frame: &CaptureFrame,
    ) {
        let texture = thumb_texture(ctx, id, frame);
        let pinned = self.selected.as_deref().map(str::to_owned);
        self.thumbs
            .insert_ready(id.to_owned(), texture, pinned.as_deref());
    }

    fn ensure_initial_load(&mut self) {
        if self.io.is_none() {
            return;
        }
        let Some(io) = self.io.as_mut() else {
            return;
        };
        if !self.loaded && !io.loading {
            io.request_load(self.dir.clone(), self.limit);
        }
        if self.reload_requested && !io.loading {
            self.reload_requested = false;
            io.request_load(self.dir.clone(), self.limit);
        }
    }

    fn poll_io(&mut self, ctx: &egui::Context) {
        let Some(io) = self.io.as_mut() else {
            return;
        };
        let responses = io.poll();
        if responses.is_empty() {
            return;
        }
        for response in responses {
            match response {
                IoResponse::Loaded { payload, stats } => {
                    self.apply_payload(*payload);
                    self.disk_stats = stats;
                }
                IoResponse::Thumb { id, frame } => {
                    if !self.entries.iter().any(|entry| entry.id == id) {
                        continue;
                    }
                    let pinned = self.selected.as_deref().map(str::to_owned);
                    match frame {
                        Ok(frame) => {
                            let texture = thumb_texture(ctx, &id, &frame);
                            self.thumbs.insert_ready(id, texture, pinned.as_deref());
                        }
                        Err(_) => {
                            self.thumbs.mark_missing(&id);
                        }
                    }
                }
                IoResponse::Full { id, frame } => {
                    if self.selected.as_deref() != Some(id.as_str())
                        || !self.entries.iter().any(|entry| entry.id == id)
                    {
                        continue;
                    }
                    let slot = match frame {
                        Ok(frame) => ThumbSlot::Ready(full_texture(ctx, &id, &frame)),
                        Err(_) => ThumbSlot::Missing,
                    };
                    self.detail_full = Some((id, slot));
                }
            }
        }
        self.dirty = true;
    }

    fn ensure_thumbnail_for_index(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx) else {
            return;
        };
        if entry.thumb_missing || self.thumbs.contains_key(&entry.id) {
            return;
        }
        let id = entry.id.clone();
        self.requested_thumb_ids.insert(id.clone());
        if let Some(io) = self.io.as_mut() {
            io.request_thumb(self.dir.clone(), id.clone());
            self.thumbs.insert_pending(id);
        }
    }

    fn filter_cache_key(&self, now: u64) -> FilterCacheKey {
        FilterCacheKey {
            entries_version: self.entries_version,
            entries_len: self.entries.len(),
            tools_enabled: self.tools_enabled,
            time_range: self.time_range,
            mode_filter: self.mode_filter,
            favorites_only: self.favorites_only,
            note_query: self.note_query.clone(),
            time_bucket: filter_time_bucket(self.time_range, now),
            language: i18n::current(),
        }
    }

    /// 缓存筛选与排序结果（索引切片），仅在数据或条件变化时重算。
    fn ensure_filtered_cache(&mut self, now: u64) {
        let bucket = filter_time_bucket(self.time_range, now);
        let cache_hit = self.filtered_cache.key.as_ref().is_some_and(|key| {
            key.entries_version == self.entries_version
                && key.entries_len == self.entries.len()
                && key.tools_enabled == self.tools_enabled
                && key.time_range == self.time_range
                && key.mode_filter == self.mode_filter
                && key.favorites_only == self.favorites_only
                && key.time_bucket == bucket
                && key.language == i18n::current()
                && key.note_query == self.note_query
        });
        if cache_hit {
            return;
        }
        // Jump to the first result on a new filter, not on background refreshes.
        self.filtered_cache.reset_scroll |= self.filtered_cache.key.as_ref().is_some_and(|key| {
            key.time_range != self.time_range
                || key.mode_filter != self.mode_filter
                || key.favorites_only != self.favorites_only
                || key.note_query != self.note_query
        });
        self.filtered_cache.indices = compute_visible_indices(
            &self.entries,
            self.tools_enabled,
            self.time_range,
            self.mode_filter,
            self.favorites_only,
            &self.note_query,
            now,
        );
        // Reuse the same grouping for drawing and arrow navigation across frames.
        let mut groups: Vec<GalleryGroup> = Vec::new();
        for &idx in &self.filtered_cache.indices {
            let entry = &self.entries[idx];
            let key = time::group_key(entry.created_at, now, entry.favorite, self.tools_enabled);
            match groups.last_mut() {
                Some((last, indices)) if *last == key => indices.push(idx),
                _ => groups.push((key, vec![idx])),
            }
        }
        self.filtered_cache.groups = Arc::new(groups);
        self.filtered_cache.key = Some(self.filter_cache_key(now));
        self.prune_invisible_selected_ids();
    }

    /// 当前筛选 + 收藏置顶后的条目快照（供外部/测试只读检查）。
    pub fn visible_entries(&self, now: u64) -> Vec<HistoryEntryView> {
        compute_visible_indices(
            &self.entries,
            self.tools_enabled,
            self.time_range,
            self.mode_filter,
            self.favorites_only,
            &self.note_query,
            now,
        )
        .into_iter()
        .map(|idx| self.entries[idx].clone())
        .collect()
    }

    fn filters_active(&self) -> bool {
        self.time_range != TimeRange::All
            || self.mode_filter != ModeFilter::All
            || self.favorites_only
            || !self.note_query.trim().is_empty()
    }
}

fn filter_time_bucket(range: TimeRange, now: u64) -> i64 {
    match range {
        // 按分钟分桶而非每秒分桶，避免 7/30 天视图下每秒触发整表重筛与重排。
        TimeRange::SevenDays | TimeRange::ThirtyDays => (now / 60_000) as i64,
        TimeRange::All | TimeRange::Today => time::local_day(&time::local_from_millis(now)),
    }
}

fn compute_visible_indices(
    entries: &[HistoryEntryView],
    tools_enabled: bool,
    time_range: TimeRange,
    mode_filter: ModeFilter,
    favorites_only: bool,
    note_query: &str,
    now: u64,
) -> Vec<usize> {
    let query = note_query.to_lowercase();
    let terms: Vec<_> = query.split_whitespace().collect();
    let mut indices: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            if !tools_enabled {
                return Some(idx);
            }
            let keep = time::within_range(entry.created_at, time_range, now)
                && mode_filter
                    .token()
                    .is_none_or(|mode| entry.mode.as_deref() == Some(mode))
                && (!favorites_only || entry.favorite)
                && entry_matches(entry, &terms, now);
            keep.then_some(idx)
        })
        .collect();
    if tools_enabled {
        indices.sort_by(|&left, &right| {
            entries[right]
                .favorite
                .cmp(&entries[left].favorite)
                .then_with(|| entries[right].created_at.cmp(&entries[left].created_at))
        });
    }
    indices
}

fn thumb_texture(ctx: &egui::Context, id: &str, frame: &CaptureFrame) -> egui::TextureHandle {
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [frame.width as usize, frame.height as usize],
        &frame.rgba,
    );
    ctx.load_texture(
        format!("cropmark-history-thumb-{id}"),
        image,
        egui::TextureOptions::LINEAR,
    )
}

fn full_texture(ctx: &egui::Context, id: &str, frame: &CaptureFrame) -> egui::TextureHandle {
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [frame.width as usize, frame.height as usize],
        &frame.rgba,
    );
    ctx.load_texture(
        format!("cropmark-history-full-{id}"),
        image,
        egui::TextureOptions::LINEAR,
    )
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// 与后端 `sanitize_note` 一致：换行/制表符折成空格，去掉控制字符，
/// 截断到 500 个 Unicode 标量值，再裁掉两端空白。
fn normalize_note(value: &str) -> String {
    let mut cleaned = String::new();
    let mut count = 0usize;
    for ch in value.chars() {
        if count >= NOTE_MAX_CHARS {
            break;
        }
        let mapped = match ch {
            '\n' | '\r' | '\t' => ' ',
            ch if ch.is_control() => continue,
            ch => ch,
        };
        cleaned.push(mapped);
        count += 1;
    }
    cleaned.trim().to_string()
}

/// R6/R7: 扩展搜索覆盖备注文本、离线 OCR 全文索引、采集模式（中英文/token）、尺寸（WxH）与日期。
fn entry_matches(entry: &HistoryEntryView, terms: &[&str], now: u64) -> bool {
    if terms.is_empty() {
        return true;
    }
    let note_lower = entry.note.to_lowercase();
    let ocr_lower = entry
        .ocr_text
        .as_deref()
        .unwrap_or_default()
        .to_lowercase();
    let mode_token = entry.mode.as_deref().unwrap_or_default().to_lowercase();
    let mode_label = entry
        .mode
        .as_deref()
        .and_then(mode_label_key)
        .map(|key| i18n::t(key).to_lowercase())
        .unwrap_or_default();
    let dims_x = format!("{}x{}", entry.width, entry.height);
    let dims_mul = format!("{}×{}", entry.width, entry.height);
    let civil = time::local_from_millis(entry.created_at);
    let date_iso = format!("{:04}-{:02}-{:02}", civil.year, civil.month, civil.day);
    let date_slash = format!("{:04}/{:02}/{:02}", civil.year, civil.month, civil.day);
    let formatted = time::format_civil(&civil, &time::local_from_millis(now), i18n::current());
    let label_lower = formatted.label.to_lowercase();
    let title_lower = formatted.title.to_lowercase();

    terms.iter().all(|&needle| {
        note_lower.contains(needle)
            || ocr_lower.contains(needle)
            || mode_token.contains(needle)
            || mode_label.contains(needle)
            || dims_x.contains(needle)
            || dims_mul.contains(needle)
            || date_iso.contains(needle)
            || date_slash.contains(needle)
            || label_lower.contains(needle)
            || title_lower.contains(needle)
    })
}

/// 在历史条目的离线 OCR 索引文本中提取命中关键词附近的高亮摘要片段（R6）。
pub fn ocr_match_snippet(ocr_text: &str, query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if terms.is_empty() || ocr_text.trim().is_empty() {
        return None;
    }
    let chars: Vec<char> = ocr_text.chars().collect();
    let lower_chars: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let mut best_pos: Option<usize> = None;
    for term in &terms {
        let needle: Vec<char> = term.chars().collect();
        if needle.is_empty() || needle.len() > lower_chars.len() {
            continue;
        }
        if let Some(pos) = lower_chars
            .windows(needle.len())
            .position(|window| window == needle.as_slice())
        {
            best_pos = Some(best_pos.map_or(pos, |cur| cur.min(pos)));
        }
    }
    let hit_char = best_pos?;
    let start = hit_char.saturating_sub(14);
    let end = (hit_char + 36).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    Some(out)
}

fn mode_label_key(mode: &str) -> Option<&'static str> {
    match mode {
        "region" => Some("history.mode.region"),
        "window" => Some("history.mode.window"),
        "fullscreen" => Some("history.mode.fullscreen"),
        "long" => Some("history.mode.long"),
        _ => None,
    }
}

fn grid_columns(avail_width: f32) -> usize {
    ((avail_width + GRID_GAP) / (MIN_CARD_WIDTH + GRID_GAP))
        .floor()
        .clamp(1.0, MAX_GRID_COLUMNS as f32) as usize
}

fn card_dimensions(avail_width: f32, columns: usize) -> (f32, f32, f32) {
    let cols = columns.max(1) as f32;
    let card_w = ((avail_width - GRID_GAP * (cols - 1.0)) / cols).max(120.0);
    let thumb_h = (card_w * 0.60).clamp(96.0, 168.0);
    let card_h = thumb_h + CARD_FOOTER_HEIGHT;
    (card_w, thumb_h, card_h)
}

/// 独立历史窗口入口（保留既有签名，底层复用可嵌入的 [`history_content_ui`]）。
pub fn history_ui(ui: &mut Ui, view: &mut HistoryView) -> HistoryOutcome {
    let palette = Palette::from_ui(ui);
    egui::CentralPanel::default()
        .frame(
            Frame::new()
                .fill(palette.bg)
                .inner_margin(egui::Margin::symmetric(22, 18)),
        )
        .show(ui, |ui| history_content_ui(ui, view, false))
        .inner
}

/// 可嵌入主中心或独立窗口的历史素材画廊内容。
///
/// `embedded == true` 时隐藏独立关闭按钮，Esc 仅关闭确认条/详情抽屉而不关闭外层主中心。
pub fn history_content_ui(ui: &mut Ui, view: &mut HistoryView, embedded: bool) -> HistoryOutcome {
    view.poll_io(ui.ctx());
    view.ensure_initial_load();

    let now = now_millis();
    if view
        .pending_undo
        .as_ref()
        .is_some_and(|pending| pending.expires_at <= now)
    {
        view.pending_undo = None;
    }
    if view
        .status
        .as_ref()
        .and_then(|status| status.until)
        .is_some_and(|until| Instant::now() >= until)
    {
        view.status = None;
    }

    let mut commands = Vec::new();
    view.ensure_filtered_cache(now);
    let mut close = handle_keys(ui, view, embedded, &mut commands);
    view.reconcile_note_ime();

    let capture = content(ui, view, now, embedded, &mut commands, &mut close);
    view.reconcile_note_ime();

    // 仅在无 EventLoopProxy 唤醒回调（如无头单测）时退回轻量轮询；
    // 生产运行由 IoService 完成 IO 后主动唤醒事件循环，零盲轮询。
    if !view.has_wake_callback()
        && view.io.as_ref().is_some_and(|io| {
            io.loading || !io.requested_thumbs.is_empty() || io.requested_full.is_some()
        })
    {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    }
    if let Some(deadline) = view.status.as_ref().and_then(|status| status.until) {
        ui.ctx()
            .request_repaint_after(deadline.saturating_duration_since(Instant::now()));
    }
    view.focused = ui.ctx().memory(|memory| memory.focused());
    view.had_text_edit_focus = ui.ctx().text_edit_focused();

    if capture {
        return HistoryOutcome::Capture;
    }
    if close && !embedded {
        return HistoryOutcome::Close;
    }
    if commands.is_empty() {
        HistoryOutcome::None
    } else {
        HistoryOutcome::Commands(commands)
    }
}

fn handle_keys(
    ui: &mut Ui,
    view: &mut HistoryView,
    embedded: bool,
    commands: &mut Vec<HistoryCommand>,
) -> bool {
    let mut close = false;
    let selected_visible_idx = view.selected.as_deref().and_then(|selected_id| {
        view.filtered_cache
            .indices
            .iter()
            .copied()
            .find(|&idx| view.entries[idx].id == selected_id)
    });
    if view.selected.is_some() && selected_visible_idx.is_none() {
        view.selected = None;
        view.reconcile_detail_full();
    }

    if egui::Popup::is_any_open(ui.ctx()) {
        if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            egui::Popup::close_all(ui.ctx());
        }
        return false;
    }
    if ui.ctx().text_edit_focused() {
        return false;
    }

    if ui.input(|input| input.key_pressed(Key::Escape)) {
        if view.had_text_edit_focus {
            let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
        } else if view.quicklook_open {
            let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
            view.close_quicklook();
        } else if view.confirm.take().is_some() {
            let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
            view.dirty = true;
        } else if !view.selected_ids.is_empty() {
            let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
            view.selected_ids.clear();
            view.dirty = true;
        } else if selected_visible_idx.is_some() && view.selected.take().is_some() {
            let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
            view.reconcile_detail_full();
            view.dirty = true;
        } else if !embedded {
            close = true;
        }
    }

    if ui.input(|input| input.modifiers.command && input.key_pressed(Key::F)) && view.tools_enabled
    {
        view.focus_search = true;
    }

    if ui.ctx().text_edit_focused() || view.confirm.is_some() {
        return close;
    }

    // R11: Cmd/Ctrl+Z 在撤销条存活期间一键恢复刚删除/清空的记录。
    if view.pending_undo.is_some()
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, Key::Z))
    {
        commands.push(HistoryCommand::Undo);
        return close;
    }

    // R11: Space 弹出/关闭当前选中记录的 QuickLook 大图预览（关闭时释放全分辨率纹理）。
    if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Space)) {
        if view.quicklook_open {
            view.close_quicklook();
            return close;
        } else if let Some(idx) = selected_visible_idx {
            if !view.entries[idx].image_missing {
                view.quicklook_open = true;
                view.ensure_detail_full(idx);
                view.dirty = true;
                return close;
            }
        }
    }

    // R11: Cmd/Ctrl+A 全选当前筛选结果（QuickLook 打开时不抢占）。
    if !view.quicklook_open
        && !view.filtered_cache.indices.is_empty()
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, Key::A))
    {
        for &idx in &view.filtered_cache.indices {
            view.selected_ids.insert(view.entries[idx].id.clone());
        }
        view.dirty = true;
        return close;
    }

    if !view.selected_ids.is_empty()
        && ui.input(|input| {
            input.modifiers.is_none()
                && (input.key_pressed(Key::Delete) || input.key_pressed(Key::Backspace))
        })
    {
        let ids = ordered_selected_ids(view);
        if !ids.is_empty() {
            view.confirm = Some(Confirm {
                kind: ConfirmKind::DeleteBatch,
                id: None,
                ids,
            });
            view.confirm_focus = true;
            view.dirty = true;
            return close;
        }
    }

    // 选中条目且当前可见时支持快捷键：Ctrl/Cmd+C 复制、Enter 再编辑、P 贴图、Delete/Backspace 删除。
    if let Some(idx) = view.selected.as_deref().and_then(|selected_id| {
        view.filtered_cache
            .indices
            .iter()
            .copied()
            .find(|&idx| view.entries[idx].id == selected_id)
    }) {
        let entry = &view.entries[idx];
        let focused = ui.ctx().memory(|m| m.focused());
        let focused_on_selected_card = focused.is_some()
            && view
                .selected_card_id
                .as_ref()
                .is_some_and(|(id, card_id)| id == &entry.id && Some(*card_id) == focused);
        let allow_bare_enter = focused.is_none() || focused_on_selected_card;
        if !entry.image_missing {
            if ui.input(|input| input.modifiers.command && input.key_pressed(Key::C)) {
                commands.push(HistoryCommand::Copy {
                    id: entry.id.clone(),
                });
            } else if ui.input_mut(|input| {
                input.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, Key::S)
            }) {
                commands.push(HistoryCommand::QuickSave {
                    id: entry.id.clone(),
                });
            } else if ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, Key::S)) {
                commands.push(HistoryCommand::Save {
                    id: entry.id.clone(),
                });
            } else if allow_bare_enter
                && ui.input(|input| input.modifiers.is_none() && input.key_pressed(Key::Enter))
            {
                commands.push(HistoryCommand::Reedit {
                    id: entry.id.clone(),
                });
            } else if ui.input(|input| input.modifiers.is_none() && input.key_pressed(Key::P)) {
                commands.push(HistoryCommand::Pin {
                    id: entry.id.clone(),
                });
            }
        }
        if ui.input(|input| {
            input.modifiers.is_none()
                && (input.key_pressed(Key::Delete) || input.key_pressed(Key::Backspace))
        }) {
            view.confirm = Some(Confirm {
                kind: ConfirmKind::Delete,
                id: Some(entry.id.clone()),
                ids: Vec::new(),
            });
            view.confirm_focus = true;
            view.dirty = true;
        }
    }

    let indices = &view.filtered_cache.indices;
    if indices.is_empty() {
        view.selected = None;
        return close;
    }

    enum NavDir {
        Left,
        Right,
        Up,
        Down,
    }
    let dir = ui.input(|input| {
        if input.key_pressed(Key::ArrowRight) {
            Some(NavDir::Right)
        } else if input.key_pressed(Key::ArrowLeft) {
            Some(NavDir::Left)
        } else if input.key_pressed(Key::ArrowDown) {
            Some(NavDir::Down)
        } else if input.key_pressed(Key::ArrowUp) {
            Some(NavDir::Up)
        } else {
            None
        }
    });
    if let Some(dir) = dir {
        let current = view.selected.as_deref().and_then(|id| {
            indices
                .iter()
                .position(|&idx| view.entries[idx].id.as_str() == id)
        });
        let next_entry_idx = match (current, dir) {
            (None, NavDir::Right | NavDir::Down) => indices[0],
            (None, NavDir::Left | NavDir::Up) => *indices.last().unwrap(),
            (Some(pos), NavDir::Right) => indices[(pos + 1).min(indices.len() - 1)],
            (Some(pos), NavDir::Left) => indices[pos.saturating_sub(1)],
            (Some(pos), direction) => step_visual_vertical(
                &view.filtered_cache.groups,
                indices[pos],
                matches!(direction, NavDir::Down),
                view.last_columns.max(1),
            ),
        };
        let id = view.entries[next_entry_idx].id.clone();
        view.selected = Some(id.clone());
        view.selection_anchor = Some(id);
        view.reconcile_detail_full();
        view.scroll_to_selected = true;
        view.dirty = true;
    }
    close
}

fn ordered_selected_ids(view: &HistoryView) -> Vec<String> {
    view.filtered_cache
        .indices
        .iter()
        .filter_map(|&idx| {
            let id = &view.entries[idx].id;
            view.selected_ids.contains(id).then(|| id.clone())
        })
        .collect()
}

fn step_visual_vertical(
    groups: &[GalleryGroup],
    current: usize,
    down: bool,
    columns: usize,
) -> usize {
    let mut rows = groups
        .iter()
        .flat_map(|(_, entries)| entries.chunks(columns));
    let mut previous = None;
    while let Some(row) = rows.next() {
        if let Some(col) = row.iter().position(|&idx| idx == current) {
            let target = if down { rows.next() } else { previous }.unwrap_or(row);
            return target[col.min(target.len() - 1)];
        }
        previous = Some(row);
    }
    current
}

fn content(
    ui: &mut Ui,
    view: &mut HistoryView,
    now: u64,
    embedded: bool,
    commands: &mut Vec<HistoryCommand>,
    close: &mut bool,
) -> bool {
    let palette = Palette::from_ui(ui);

    toolbar(ui, view, embedded, commands, close);
    filter_pills(ui, view);
    // 筛选交互可能改动了条件，再次确保缓存同步。
    view.ensure_filtered_cache(now);

    if let Some(notice) = view.notice.clone() {
        banner(ui, &notice, palette.warning_soft, palette.warning);
    }
    if let Some(error) = view.load_error.clone() {
        banner(ui, &error, palette.danger_soft, palette.danger);
    }
    if let Some(status) = &view.status {
        let (bg, fg) = if status.error {
            (palette.danger_soft, palette.danger)
        } else {
            (palette.success_soft, palette.success)
        };
        banner(ui, &status.text, bg, fg);
    }

    confirm_bar(ui, view, commands);
    batch_bar(ui, view, commands);
    undo_bar(ui, view, now, commands);

    if view.loading && !view.loaded {
        ui.add_space(32.0);
        ui.vertical_centered(|ui| {
            ui.add(egui::Spinner::new().size(24.0));
            ui.add_space(8.0);
            ui.label(RichText::new(i18n::t("history.loading")).color(palette.muted));
        });
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        return false;
    }

    if view.filtered_cache.indices.is_empty() {
        return empty_state(ui, view);
    }

    // 确认选中条目仍在可见集合内，决定是否展开右侧详情抽屉。
    let selected_idx = view.selected.as_deref().and_then(|sel_id| {
        view.filtered_cache
            .indices
            .iter()
            .copied()
            .find(|&idx| view.entries[idx].id == sel_id)
    });
    view.reconcile_detail_full();

    if let Some(idx) = selected_idx {
        view.ensure_thumbnail_for_index(idx);
        if view.quicklook_open {
            view.ensure_detail_full(idx);
        }
    } else if view.quicklook_open {
        view.close_quicklook();
    }

    let total_w = ui.available_width();
    let total_h = ui.available_height().max(120.0);
    let drawer_gap = 16.0;
    let drawer_w = selected_idx.map(|_| {
        if total_w < 680.0 {
            (total_w * 0.45).clamp(266.0, 290.0)
        } else {
            (total_w * 0.34).clamp(284.0, 340.0)
        }
    });
    let gallery_w = match drawer_w {
        Some(dw) => (total_w - dw - drawer_gap).max(200.0),
        None => total_w,
    };

    ui.allocate_ui_with_layout(
        vec2(total_w, total_h),
        Layout::left_to_right(Align::TOP),
        |ui| {
            ui.spacing_mut().item_spacing.x = drawer_gap;
            ui.allocate_ui_with_layout(
                vec2(gallery_w, total_h),
                Layout::top_down(Align::LEFT),
                |ui| {
                    gallery_grid(ui, view, now, commands);
                },
            );
            if let Some(idx) = selected_idx {
                if let Some(dw) = drawer_w {
                    ui.allocate_ui_with_layout(
                        vec2(dw, total_h),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            detail_drawer(ui, view, idx, now, commands);
                        },
                    );
                }
            }
        },
    );

    if view.quicklook_open {
        if let Some(idx) = selected_idx {
            quicklook_overlay(ui, view, idx, commands);
        } else {
            view.close_quicklook();
        }
    }
    false
}

/// R11: Space 触发的大图快速预览浮层（复用 `detail_full` 全分辨率纹理，关闭时立即释放），
/// 支持顶部快捷操作（复制/贴图/编辑/上下张切换）。
fn quicklook_overlay(
    ui: &mut Ui,
    view: &mut HistoryView,
    idx: usize,
    commands: &mut Vec<HistoryCommand>,
) {
    let Some(entry) = view.entries.get(idx).cloned() else {
        view.close_quicklook();
        return;
    };
    let palette = Palette::from_ui(ui);
    let screen = ui.ctx().content_rect();
    let mut should_close = false;
    let visible = &view.filtered_cache.indices;
    let pos_in_visible = visible.iter().position(|&v| v == idx);
    let prev_id = pos_in_visible
        .and_then(|pos| pos.checked_sub(1))
        .and_then(|pos| visible.get(pos))
        .and_then(|&entry_idx| view.entries.get(entry_idx))
        .map(|item| item.id.clone());
    let next_id = pos_in_visible
        .and_then(|pos| visible.get(pos + 1))
        .and_then(|&entry_idx| view.entries.get(entry_idx))
        .map(|item| item.id.clone());
    let mut nav_target: Option<String> = None;

    egui::Area::new(Id::unique("cropmark-history-quicklook"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(screen.size());
            ui.set_max_size(screen.size());
            let backdrop_resp = ui.allocate_response(screen.size(), Sense::click());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_black_alpha(196));

            let panel_w = (screen.width() * 0.88).clamp(360.0, 1280.0);
            let panel_h = (screen.height() * 0.86).clamp(280.0, 860.0);
            let panel_rect = Rect::from_center_size(screen.center(), vec2(panel_w, panel_h));

            ui.painter().rect(
                panel_rect,
                CornerRadius::same(14),
                palette.elevated,
                Stroke::new(1.0, palette.line_strong),
                StrokeKind::Inside,
            );

            let inner = panel_rect.shrink2(vec2(16.0, 12.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
            child.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::t("history.quicklook.title"))
                        .size(15.0)
                        .strong()
                        .color(palette.ink),
                );
                ui.label(
                    RichText::new(format!("{} × {}", entry.width, entry.height))
                        .font(egui::FontId::monospace(12.0))
                        .color(palette.muted),
                );
                if let Some(id) = prev_id.as_ref() {
                    if design::icon_button(ui, "left", "‹").clicked() {
                        nav_target = Some(id.clone());
                    }
                }
                if let Some(id) = next_id.as_ref() {
                    if design::icon_button(ui, "right", "›").clicked() {
                        nav_target = Some(id.clone());
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if design::icon_button(ui, "close", &i18n::t("preview.close")).clicked() {
                        should_close = true;
                    }
                    if design::icon_button(ui, "edit", &i18n::t("history.reedit")).clicked() {
                        commands.push(HistoryCommand::Reedit {
                            id: entry.id.clone(),
                        });
                        should_close = true;
                    }
                    if design::icon_button(ui, "pin", &i18n::t("history.pin")).clicked() {
                        commands.push(HistoryCommand::Pin {
                            id: entry.id.clone(),
                        });
                    }
                    if design::icon_button(ui, "copy", &i18n::t("history.copy")).clicked() {
                        commands.push(HistoryCommand::Copy {
                            id: entry.id.clone(),
                        });
                    }
                    ui.label(
                        RichText::new(i18n::t("history.quicklook.hint"))
                            .small()
                            .color(palette.muted),
                    );
                });
            });
            child.add_space(8.0);
            let stage_size = child.available_size().max(vec2(120.0, 120.0));
            let (stage_rect, _) = child.allocate_exact_size(stage_size, Sense::hover());
            child
                .painter()
                .rect_filled(stage_rect, CornerRadius::same(10), palette.panel);
            let full_slot = view
                .detail_full
                .as_ref()
                .filter(|(id, slot)| id == &entry.id && matches!(slot, ThumbSlot::Ready(_)))
                .map(|(_, slot)| slot.clone());
            let slot = full_slot.or_else(|| view.thumbs.get_and_touch(&entry.id));
            paint_thumbnail_stage(&mut child, stage_rect.shrink(8.0), &entry, slot);

            if backdrop_resp.clicked() {
                if let Some(pos) = backdrop_resp.interact_pointer_pos() {
                    if !panel_rect.contains(pos) {
                        should_close = true;
                    }
                }
            }
        });

    if should_close {
        view.close_quicklook();
    } else if let Some(target_id) = nav_target {
        view.selected = Some(target_id);
        view.detail_full = None;
        view.dirty = true;
    }
}

fn batch_bar(ui: &mut Ui, view: &mut HistoryView, commands: &mut Vec<HistoryCommand>) {
    if view.selected_ids.is_empty() {
        return;
    }
    let ids = ordered_selected_ids(view);
    if ids.is_empty() {
        view.selected_ids.clear();
        return;
    }
    let palette = Palette::from_ui(ui);
    let all_fav = ids.iter().all(|id| {
        view.entries
            .iter()
            .find(|e| &e.id == id)
            .is_some_and(|e| e.favorite)
    });
    let all_visible_selected = ids.len() >= view.filtered_cache.indices.len();
    design::floating_island(ui)
        .inner_margin(egui::Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                design::status_badge(
                    ui,
                    &i18n::tp(
                        "history.batch.selected",
                        &[("count", &ids.len().to_string())],
                    ),
                    BadgeTone::Accent,
                );
                if !all_visible_selected
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new(i18n::t("history.batch.select_all"))
                                    .size(12.5)
                                    .color(palette.ink),
                            )
                            .corner_radius(7),
                        )
                        .clicked()
                {
                    for &idx in &view.filtered_cache.indices {
                        view.selected_ids.insert(view.entries[idx].id.clone());
                    }
                    view.dirty = true;
                }
                let fav_label = i18n::t(if all_fav {
                    "history.batch.unfavorite"
                } else {
                    "history.batch.favorite"
                });
                if design::action(ui, "star", &fav_label, false).clicked() {
                    commands.push(HistoryCommand::SetFavoriteBatch {
                        ids: ids.clone(),
                        favorite: !all_fav,
                    });
                }
                if design::action(ui, "export", &i18n::t("history.batch.export"), false).clicked() {
                    commands.push(HistoryCommand::ExportBatch { ids: ids.clone() });
                }
                if design::action(ui, "pin", &i18n::t("history.batch.pin"), false).clicked() {
                    commands.push(HistoryCommand::PinBatch { ids: ids.clone() });
                }
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(i18n::t("history.batch.delete"))
                                .size(12.5)
                                .color(palette.danger)
                                .strong(),
                        )
                        .fill(palette.danger_soft)
                        .corner_radius(8),
                    )
                    .clicked()
                {
                    view.confirm = Some(Confirm {
                        kind: ConfirmKind::DeleteBatch,
                        id: None,
                        ids: ids.clone(),
                    });
                    view.confirm_focus = true;
                    view.dirty = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if design::action(ui, "close", &i18n::t("history.batch.clear"), false)
                        .clicked()
                    {
                        view.selected_ids.clear();
                        view.dirty = true;
                    }
                });
            });
        });
    ui.add_space(8.0);
}

fn banner(ui: &mut Ui, text: &str, fill: Color32, fg: Color32) {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, fg.gamma_multiply(0.35)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(fg).size(13.0));
        });
    ui.add_space(6.0);
}

fn empty_state(ui: &mut Ui, view: &mut HistoryView) -> bool {
    let palette = Palette::from_ui(ui);
    ui.add_space(((ui.available_height() - 278.0) * 0.42).max(12.0));
    ui.vertical_centered(|ui| {
        if ui.available_height() > 270.0 {
            let (rect, _) = ui.allocate_exact_size(vec2(200.0, 144.0), Sense::hover());
            design::paint(ui, "landscape", rect.center(), rect.size(), Color32::WHITE);
            ui.add_space(10.0);
        }
        if view.entries.is_empty() {
            ui.label(
                RichText::new(i18n::t("history.empty"))
                    .size(18.0)
                    .strong()
                    .variation("wght", 625.0)
                    .color(palette.ink),
            );
            ui.add_space(4.0);
            ui.label(RichText::new(i18n::t("history.empty_hint")).color(palette.muted));
            ui.add_space(10.0);
            return design::action(ui, "capture", &i18n::t("guide.start_capture"), true).clicked();
        } else {
            ui.label(
                RichText::new(i18n::t("history.filter.empty"))
                    .size(15.0)
                    .color(palette.ink),
            );
            ui.add_space(8.0);
            if view.filters_active()
                && design::action(ui, "close", &i18n::t("history.filter.clear"), false).clicked()
            {
                clear_filters(view);
            }
        }
        false
    })
    .inner
}

fn layout_toggle(ui: &mut Ui, list: bool) -> egui::Response {
    let (icon, label) = if list {
        ("grid", "history.show_grid")
    } else {
        ("list", "history.show_list")
    };
    design::icon_button(ui, icon, &i18n::t(label))
}

fn toolbar(
    ui: &mut Ui,
    view: &mut HistoryView,
    embedded: bool,
    commands: &mut Vec<HistoryCommand>,
    close: &mut bool,
) {
    let palette = Palette::from_ui(ui);
    let visible_count = view.filtered_cache.indices.len();
    let count = if view.tools_enabled && view.filters_active() {
        i18n::tp(
            "history.count_filtered",
            &[
                ("count", &visible_count.to_string()),
                ("total", &view.entries.len().to_string()),
            ],
        )
    } else {
        i18n::tp(
            "history.count",
            &[("count", &view.entries.len().to_string())],
        )
    };
    let narrow = ui.available_width() < 620.0;
    let draw_search = |ui: &mut Ui, view: &mut HistoryView| {
        let search = design::search(
            ui,
            Id::unique("cropmark-history-search"),
            &mut view.note_query,
            i18n::t("history.filter.note_placeholder"),
            i18n::t("history.filter.note_label"),
        );
        if view.focus_search {
            search.request_focus();
            view.focus_search = false;
        }
        if search.changed() {
            view.dirty = true;
        }
    };

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(i18n::t("history.title"))
                .size(24.0)
                .strong()
                .variation("wght", 625.0)
                .color(palette.ink),
        );
        ui.add_space(4.0);
        ui.label(RichText::new(&count).size(13.0).color(palette.muted));

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if !embedded
                && design::icon_button(ui, "close", &i18n::t("history.close")).clicked()
            {
                *close = true;
            }
            let has_entries = !view.entries.is_empty();
            let has_orphans = view.disk_stats.orphan_files > 0;
            let has_more = has_entries || has_orphans;
            let more_btn = ui.add_enabled(has_more, |ui: &mut Ui| {
                design::icon_button(ui, "more", &i18n::t("history.more"))
            });
            if has_orphans {
                ui.painter().circle_filled(
                    more_btn.rect.right_top() + vec2(-5.0, 5.0),
                    3.5,
                    palette.warning,
                );
            }
            if has_more {
                egui::Popup::menu(&more_btn)
                    .id(Id::unique("cropmark-history-more-menu"))
                    .show(|ui| {
                        ui.set_min_width(180.0);
                        if has_orphans {
                            if ui
                                .button(i18n::tp(
                                    "history.cleanup_orphans_short",
                                    &[("count", &view.disk_stats.orphan_files.to_string())],
                                ))
                                .clicked()
                            {
                                commands.push(HistoryCommand::CleanupOrphans);
                                ui.close();
                            }
                            if has_entries {
                                ui.separator();
                            }
                        }
                        if has_entries {
                            if ui
                                .button(i18n::t("settings.history.rebuild_ocr"))
                                .clicked()
                            {
                                commands.push(HistoryCommand::RebuildOcrIndex);
                                ui.close();
                            }
                            if ui
                                .button(i18n::t("settings.history.clear_ocr"))
                                .clicked()
                            {
                                commands.push(HistoryCommand::ClearOcrIndex);
                                ui.close();
                            }
                            ui.separator();
                            if ui
                                .button(
                                    RichText::new(i18n::t("history.clear")).color(palette.danger),
                                )
                                .clicked()
                            {
                                view.confirm = Some(Confirm {
                                    kind: ConfirmKind::Clear,
                                    id: None,
                                    ids: Vec::new(),
                                });
                                view.confirm_focus = true;
                                view.dirty = true;
                                ui.close();
                            }
                        }
                    });
            }
            if has_entries && layout_toggle(ui, view.list_view).clicked() {
                view.list_view = !view.list_view;
                view.filtered_cache.reset_scroll = true;
                view.scroll_to_selected = view.selected.is_some();
                view.dirty = true;
            }
            if view.tools_enabled && !narrow {
                let search_w = ui.available_width().clamp(160.0, 300.0);
                ui.allocate_ui_with_layout(
                    vec2(search_w, 32.0),
                    Layout::top_down(Align::Min),
                    |ui| draw_search(ui, view),
                );
            }
        });
    });

    if view.tools_enabled && narrow {
        ui.add_space(6.0);
        draw_search(ui, view);
    }
    ui.add_space(8.0);
}

fn filter_pills(ui: &mut Ui, view: &mut HistoryView) {
    if !view.tools_enabled {
        return;
    }

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

        let all_selected = !view.filters_active();
        if design::pill_filter(ui, &i18n::t("history.filter.all"), all_selected, None).clicked() {
            clear_filters(view);
        }

        if design::pill_filter(
            ui,
            &i18n::t("history.filter.favorites"),
            view.favorites_only,
            None,
        )
        .clicked()
        {
            view.favorites_only = !view.favorites_only;
            view.dirty = true;
        }

        let ranges = [
            TimeRange::Today,
            TimeRange::SevenDays,
            TimeRange::ThirtyDays,
        ];
        let modes = [
            ModeFilter::Region,
            ModeFilter::Window,
            ModeFilter::Fullscreen,
            ModeFilter::Long,
        ];
        view.dirty |= filter_combo(
            ui,
            &mut view.time_range,
            &ranges,
            TimeRange::key,
            "history.filter.time_label",
        );
        view.dirty |= filter_combo(
            ui,
            &mut view.mode_filter,
            &modes,
            ModeFilter::key,
            "history.filter.mode_label",
        );

        if view.filters_active()
            && design::icon_button(ui, "close", &i18n::t("history.filter.clear")).clicked()
        {
            clear_filters(view);
        }
    });
    ui.add_space(10.0);
}

fn filter_combo<T: Copy + Eq + Default>(
    ui: &mut Ui,
    current: &mut T,
    choices: &[T],
    key: fn(T) -> &'static str,
    label: &str,
) -> bool {
    let all = T::default();
    let before = *current;
    let palette = Palette::from_ui(ui);
    let selected = *current != all;
    let color = if selected {
        palette.accent
    } else {
        palette.ink
    };
    ui.spacing_mut().interact_size.y = 28.0;
    let combo = egui::ComboBox::from_id_salt(label)
        .selected_text(RichText::new(i18n::t(key(*current))).color(color))
        .width(108.0)
        .show_ui(ui, |ui| {
            for option in std::iter::once(all).chain(choices.iter().copied()) {
                ui.selectable_value(current, option, i18n::t(key(option)));
            }
        });
    ui.ctx()
        .accesskit_node_builder(combo.response.id, |node| node.set_label(i18n::t(label)));
    *current != before
}

fn clear_filters(view: &mut HistoryView) {
    view.time_range = TimeRange::All;
    view.mode_filter = ModeFilter::All;
    view.favorites_only = false;
    view.note_query.clear();
    view.dirty = true;
}

fn confirm_bar(ui: &mut Ui, view: &mut HistoryView, commands: &mut Vec<HistoryCommand>) {
    let Some(confirm) = view.confirm.clone() else {
        return;
    };
    let palette = Palette::from_ui(ui);
    Frame::new()
        .fill(palette.danger_soft)
        .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let text = match confirm.kind {
                    ConfirmKind::Delete => i18n::t("history.confirm_delete"),
                    ConfirmKind::DeleteBatch => i18n::tp(
                        "history.confirm_delete_batch",
                        &[("count", &confirm.ids.len().to_string())],
                    ),
                    ConfirmKind::Clear => i18n::t("history.confirm_clear"),
                };
                ui.label(
                    RichText::new(text)
                        .color(palette.ink)
                        .strong()
                        .variation("wght", 550.0),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let accept_label = match confirm.kind {
                        ConfirmKind::Delete | ConfirmKind::DeleteBatch => {
                            i18n::t("history.confirm_delete_accept")
                        }
                        ConfirmKind::Clear => i18n::t("history.confirm_clear_accept"),
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(accept_label)
                                    .color(Palette::on_accent_for(palette.danger, palette.is_dark))
                                    .strong(),
                            )
                            .fill(palette.danger)
                            .corner_radius(8),
                        )
                        .clicked()
                    {
                        match confirm.kind {
                            ConfirmKind::Delete => {
                                if let Some(id) = confirm.id.clone() {
                                    commands.push(HistoryCommand::Delete { id });
                                }
                            }
                            ConfirmKind::DeleteBatch => {
                                if !confirm.ids.is_empty() {
                                    commands.push(HistoryCommand::DeleteBatch {
                                        ids: confirm.ids.clone(),
                                    });
                                    view.selected_ids.clear();
                                }
                            }
                            ConfirmKind::Clear => {
                                view.note_drafts.clear();
                                view.selected_ids.clear();
                                commands.push(HistoryCommand::Clear);
                            }
                        }
                        view.confirm = None;
                        view.dirty = true;
                    }
                    let cancel = ui.add(
                        egui::Button::new(RichText::new(i18n::t("history.cancel")).color(palette.ink))
                            .fill(palette.card)
                            .corner_radius(8),
                    );
                    if view.confirm_focus {
                        cancel.request_focus();
                        view.confirm_focus = false;
                    }
                    if cancel.clicked() {
                        view.confirm = None;
                        view.dirty = true;
                    }
                });
            });
        });
    ui.add_space(8.0);
}

fn undo_bar(ui: &mut Ui, view: &mut HistoryView, now: u64, commands: &mut Vec<HistoryCommand>) {
    let Some(pending) = view.pending_undo.clone() else {
        return;
    };
    let remaining = pending.expires_at.saturating_sub(now);
    if remaining == 0 {
        view.pending_undo = None;
        return;
    }
    let palette = Palette::from_ui(ui);
    design::floating_island(ui)
        .inner_margin(egui::Margin::symmetric(14, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let key = if pending.kind == "clear" {
                    "history.undo.cleared"
                } else {
                    "history.undo.deleted"
                };
                ui.label(
                    RichText::new(i18n::tp(key, &[("count", &pending.count.to_string())]))
                        .color(palette.ink),
                );
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(i18n::t("history.undo.action"))
                                .color(palette.accent)
                                .strong(),
                        )
                        .fill(palette.accent_soft)
                        .stroke(Stroke::new(1.0, palette.accent.gamma_multiply(0.4)))
                        .corner_radius(8),
                    )
                    .clicked()
                {
                    commands.push(HistoryCommand::Undo);
                }
                let progress = (remaining as f32 / history::UNDO_WINDOW_MS as f32).clamp(0.0, 1.0);
                ui.add(
                    egui::ProgressBar::new(progress)
                        .desired_width(140.0)
                        .desired_height(6.0)
                        .corner_radius(3)
                        .fill(palette.accent),
                );
            });
        });
    ui.add_space(8.0);
    ui.ctx()
        .request_repaint_after(Duration::from_millis(remaining.min(250)));
}

fn gallery_grid(ui: &mut Ui, view: &mut HistoryView, now: u64, commands: &mut Vec<HistoryCommand>) {
    let palette = Palette::from_ui(ui);
    let avail_w = (ui.available_width() - 10.0).max(160.0);
    let columns = if view.list_view {
        1
    } else {
        grid_columns(avail_w)
    };
    view.last_columns = columns;
    let (card_w, thumb_h, card_h) = if view.list_view {
        (avail_w, 60.0, 76.0)
    } else {
        card_dimensions(avail_w, columns)
    };

    let groups = Arc::clone(&view.filtered_cache.groups);
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt("cropmark-history-list")
        .auto_shrink([false, false]);
    if std::mem::take(&mut view.filtered_cache.reset_scroll) {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll.show_viewport(ui, |ui, viewport| {
        let origin_y = ui.cursor().top();
        let expanded_top = viewport.top() - VIEWPORT_PREFETCH;
        let expanded_bottom = viewport.bottom() + VIEWPORT_PREFETCH;
        ui.spacing_mut().item_spacing = vec2(GRID_GAP, if view.list_view { 6.0 } else { GRID_GAP });

        for (group_idx, (group_key, group_entries)) in groups.iter().enumerate() {
            if group_idx > 0 {
                ui.add_space(6.0);
            }
            let header_top = ui.cursor().top() - origin_y;
            let header_bottom = header_top + GROUP_HEADER_HEIGHT;
            if header_bottom >= expanded_top && header_top <= expanded_bottom {
                ui.allocate_ui_with_layout(
                    vec2(avail_w, GROUP_HEADER_HEIGHT),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(i18n::t(group_key))
                                .size(13.5)
                                .strong()
                                .variation("wght", 600.0)
                                .color(palette.muted),
                        );
                        ui.label(
                            RichText::new(group_entries.len().to_string())
                                .size(12.0)
                                .color(palette.muted.gamma_multiply(0.75)),
                        );
                    },
                );
            } else {
                ui.allocate_space(vec2(avail_w, GROUP_HEADER_HEIGHT));
            }

            for chunk in group_entries.chunks(columns) {
                let row_top = ui.cursor().top() - origin_y;
                let row_bottom = row_top + card_h;
                let in_viewport = row_bottom >= expanded_top && row_top <= expanded_bottom;
                let contains_selected = view
                    .selected
                    .as_deref()
                    .is_some_and(|sel| chunk.iter().any(|&idx| view.entries[idx].id == sel));

                if in_viewport || (contains_selected && view.scroll_to_selected) {
                    for &idx in chunk {
                        view.ensure_thumbnail_for_index(idx);
                    }
                    let row_resp = ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GRID_GAP;
                        for &idx in chunk {
                            let entry = view.entries[idx].clone();
                            gallery_card(ui, view, &entry, now, card_w, thumb_h, card_h, commands);
                        }
                    });
                    if contains_selected && view.scroll_to_selected {
                        row_resp.response.scroll_to_me(None);
                        view.scroll_to_selected = false;
                    }
                } else {
                    ui.allocate_space(vec2(avail_w, card_h));
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn gallery_card(
    ui: &mut Ui,
    view: &mut HistoryView,
    entry: &HistoryEntryView,
    now: u64,
    card_w: f32,
    thumb_h: f32,
    card_h: f32,
    commands: &mut Vec<HistoryCommand>,
) {
    let palette = Palette::from_ui(ui);
    let selected = view.selected.as_deref() == Some(entry.id.as_str());
    let checked = view.selected_ids.contains(&entry.id);
    let multi_mode = !view.selected_ids.is_empty();
    let formatted = time::format_millis(entry.created_at, now, i18n::current());

    ui.push_id(("cropmark-history-card", entry.id.as_str()), |ui| {
        let (card_rect, card_response) =
            ui.allocate_exact_size(vec2(card_w, card_h), Sense::click_and_drag());
        if selected {
            view.selected_card_id = Some((entry.id.clone(), card_response.id));
        }
        let card_label = if entry.note.trim().is_empty() {
            format!(
                "{} {}×{}",
                formatted.label, entry.width, entry.height
            )
        } else {
            format!(
                "{} {}×{} {}",
                formatted.label, entry.width, entry.height, entry.note
            )
        };
        card_response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::accesskit::Role::Button,
                ui.is_enabled(),
                selected || checked,
                card_label.clone(),
            )
        });

        let pointer_in_card = ui.rect_contains_pointer(card_rect);
        let hovered = card_response.hovered() || pointer_in_card;
        let hover_t = ui
            .ctx()
            .animate_bool(card_response.id.with("gallery-card-hover"), hovered);

        let card_fill = if selected || checked {
            palette.card.lerp_to_gamma(palette.accent_soft, 0.35)
        } else {
            palette.card
        };
        let card_stroke = if selected || checked || card_response.has_focus() {
            Stroke::new(1.5, palette.accent)
        } else if hovered {
            Stroke::new(1.0, palette.line)
        } else {
            Stroke::NONE
        };

        // 卡片无重影、静止去框，依靠表面色差与圆角建立层次
        ui.painter().rect(
            card_rect,
            CornerRadius::same(12),
            card_fill,
            card_stroke,
            StrokeKind::Inside,
        );

        // 缩略图区域
        let list = view.list_view;
        let thumb_rect = if list {
            Rect::from_min_size(
                card_rect.min + vec2(8.0, 8.0),
                vec2((card_w * 0.28).min(96.0), thumb_h),
            )
        } else {
            Rect::from_min_size(
                card_rect.min + vec2(6.0, 6.0),
                vec2(card_w - 12.0, thumb_h - 6.0),
            )
        };
        ui.painter()
            .rect_filled(thumb_rect, CornerRadius::same(8), palette.panel);

        let slot = view.thumbs.get_and_touch(&entry.id);
        paint_thumbnail_stage(ui, thumb_rect, entry, slot);

        let mut quick_action_clicked = false;
        let show_checkbox = hovered || checked || multi_mode;
        if show_checkbox {
            let cb_rect = Rect::from_min_size(thumb_rect.left_top() + vec2(6.0, 6.0), Vec2::splat(20.0));
            let cb_resp = ui.interact(cb_rect, card_response.id.with("select-cb"), Sense::click());
            let cb_label = i18n::tp(
                "history.batch.toggle_item",
                &[("label", &card_label)],
            );
            cb_resp.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::accesskit::Role::CheckBox,
                    ui.is_enabled(),
                    checked,
                    cb_label.clone(),
                )
            });
            let (cb_fill, cb_stroke) = if checked {
                (palette.accent, Stroke::new(1.0, palette.accent))
            } else {
                (
                    Color32::from_rgba_unmultiplied(
                        palette.elevated.r(),
                        palette.elevated.g(),
                        palette.elevated.b(),
                        236,
                    ),
                    Stroke::new(1.2, palette.line_strong),
                )
            };
            ui.painter().rect(
                cb_rect,
                CornerRadius::same(5),
                cb_fill,
                cb_stroke,
                StrokeKind::Inside,
            );
            if checked {
                design::paint(ui, "check", cb_rect.center(), Vec2::splat(13.0), palette.on_accent);
            }
            if cb_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                quick_action_clicked = true;
                if checked {
                    view.selected_ids.remove(&entry.id);
                } else {
                    view.selected_ids.insert(entry.id.clone());
                }
                view.selection_anchor = Some(entry.id.clone());
                view.dirty = true;
            }
        }

        let inline_actions = list && card_w >= 420.0;
        let show_actions = inline_actions || hovered || hover_t > 0.05;
        let stack_actions = list && show_actions && !inline_actions;
        if entry.favorite && !inline_actions && (!show_checkbox || thumb_rect.width() >= 56.0) {
            let star_center = thumb_rect.right_top() + vec2(-13.0, 13.0);
            design::paint(
                ui,
                "star",
                star_center + vec2(0.0, 0.75),
                Vec2::splat(15.0),
                Color32::from_black_alpha(72),
            );
            design::paint(ui, "star", star_center, Vec2::splat(15.0), palette.favorite);
        }

        // 悬停快捷操作胶囊条（4 项高频：复制 / 贴图 / 再编辑 / 收藏）
        let bar_w = 114.0_f32.min(card_w - 10.0);
        if show_actions {
            let center = if stack_actions {
                card_rect.right_bottom() - vec2(bar_w / 2.0 + 8.0, 22.0)
            } else if list {
                card_rect.right_center() - vec2(bar_w / 2.0 + 8.0, 0.0)
            } else {
                egui::pos2(thumb_rect.center().x, thumb_rect.bottom() - 21.0)
            };
            let bar_rect = Rect::from_center_size(center, vec2(bar_w, 30.0));
            let alpha = if list { 1.0 } else { hover_t.clamp(0.0, 1.0) };
            let bar_bg = Color32::from_rgba_unmultiplied(
                palette.elevated.r(),
                palette.elevated.g(),
                palette.elevated.b(),
                (242.0 * alpha) as u8,
            );
            ui.painter().rect(
                bar_rect,
                CornerRadius::same(15),
                bar_bg,
                Stroke::new(1.0, palette.line.gamma_multiply(alpha)),
                StrokeKind::Inside,
            );

            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(bar_rect.shrink2(vec2(5.0, 2.0)))
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (icon, key, cmd) in [
                        (
                            "copy",
                            "history.copy",
                            HistoryCommand::Copy {
                                id: entry.id.clone(),
                            },
                        ),
                        (
                            "pin",
                            "history.pin",
                            HistoryCommand::Pin {
                                id: entry.id.clone(),
                            },
                        ),
                        (
                            "edit",
                            "history.reedit",
                            HistoryCommand::Reedit {
                                id: entry.id.clone(),
                            },
                        ),
                    ] {
                        let resp = compact_overlay_icon(
                            ui,
                            icon,
                            &i18n::t(key),
                            !entry.image_missing,
                            None,
                        );
                        if resp.clicked() {
                            quick_action_clicked = true;
                            commands.push(cmd);
                        }
                    }
                    let fav_key = if entry.favorite {
                        "history.unfavorite"
                    } else {
                        "history.favorite"
                    };
                    let fav_tint = entry.favorite.then_some(palette.favorite);
                    if compact_overlay_icon(ui, "star", &i18n::t(fav_key), true, fav_tint).clicked()
                    {
                        quick_action_clicked = true;
                        commands.push(HistoryCommand::SetFavorite {
                            id: entry.id.clone(),
                            favorite: !entry.favorite,
                        });
                    }
                },
            );
        }

        let text_rect = if stack_actions {
            Rect::from_min_max(
                thumb_rect.right_top() + vec2(14.0, 4.0),
                card_rect.right_top() + vec2(-12.0, 34.0),
            )
        } else if list {
            Rect::from_min_max(
                egui::pos2(thumb_rect.right() + 14.0, card_rect.center().y - 20.0),
                card_rect.right_bottom() - vec2(if show_actions { bar_w + 18.0 } else { 12.0 }, 10.0),
            )
        } else {
            Rect::from_min_max(
                egui::pos2(card_rect.left() + 11.0, card_rect.top() + thumb_h + 6.0),
                card_rect.right_bottom() - vec2(11.0, 5.0),
            )
        };
        if text_rect.width() > 24.0 {
            caption(
                ui,
                text_rect,
                entry,
                &formatted.label,
                &view.note_query,
                view.tools_enabled,
            );
        }

        if !quick_action_clicked {
            if !entry.image_missing {
                if card_response.drag_started() {
                    if let Some(pos) =
                        ui.input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()))
                    {
                        view.drag_out_origin = Some((entry.id.clone(), pos));
                        view.drag_out_triggered = false;
                    }
                }
                if card_response.dragged() && !view.drag_out_triggered {
                    if let (Some((ref drag_id, origin)), Some(curr)) = (
                        view.drag_out_origin.as_ref(),
                        ui.input(|i| i.pointer.interact_pos()),
                    ) {
                        if drag_id == &entry.id && origin.distance(curr) >= 8.0 {
                            view.drag_out_triggered = true;
                            commands.push(HistoryCommand::DragOut {
                                id: entry.id.clone(),
                            });
                        }
                    }
                }
                if !ui.input(|i| i.pointer.primary_down()) {
                    view.drag_out_origin = None;
                    view.drag_out_triggered = false;
                }
            }
            let modifiers = ui.input(|input| input.modifiers);
            if card_response.double_clicked() && !entry.image_missing && !modifiers.shift && !modifiers.command {
                commands.push(HistoryCommand::Reedit {
                    id: entry.id.clone(),
                });
            } else if card_response.clicked() {
                if modifiers.shift {
                    let anchor_id = view
                        .selection_anchor
                        .as_deref()
                        .or(view.selected.as_deref())
                        .unwrap_or(entry.id.as_str());
                    let anchor_pos = view
                        .filtered_cache
                        .indices
                        .iter()
                        .position(|&idx| view.entries[idx].id == anchor_id);
                    let target_pos = view
                        .filtered_cache
                        .indices
                        .iter()
                        .position(|&idx| view.entries[idx].id == entry.id);
                    if let (Some(a), Some(b)) = (anchor_pos, target_pos) {
                        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                        for &idx in &view.filtered_cache.indices[lo..=hi] {
                            view.selected_ids.insert(view.entries[idx].id.clone());
                        }
                    } else {
                        view.selected_ids.insert(entry.id.clone());
                    }
                    view.selected = Some(entry.id.clone());
                    view.reconcile_detail_full();
                } else if modifiers.command {
                    if checked {
                        view.selected_ids.remove(&entry.id);
                    } else {
                        view.selected_ids.insert(entry.id.clone());
                    }
                    view.selection_anchor = Some(entry.id.clone());
                    view.selected = Some(entry.id.clone());
                    view.reconcile_detail_full();
                } else {
                    view.selected_ids.clear();
                    view.selected = Some(entry.id.clone());
                    view.selection_anchor = Some(entry.id.clone());
                    view.reconcile_detail_full();
                }
                view.dirty = true;
            }
        }
        card_response.context_menu(|ui| {
            if !entry.image_missing {
                if ui.button(i18n::t("history.copy")).clicked() {
                    commands.push(HistoryCommand::Copy {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                if ui.button(i18n::t("history.detail.save")).clicked() {
                    commands.push(HistoryCommand::Save {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                if ui.button(i18n::t("history.detail.quick_save")).clicked() {
                    commands.push(HistoryCommand::QuickSave {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                if ui.button(i18n::t("history.detail.copy_file")).clicked() {
                    commands.push(HistoryCommand::CopyFile {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                ui.separator();
                if ui.button(i18n::t("history.pin")).clicked() {
                    commands.push(HistoryCommand::Pin {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                if ui.button(i18n::t("history.reedit")).clicked() {
                    commands.push(HistoryCommand::Reedit {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                if ui.button(i18n::t("history.ocr")).clicked() {
                    commands.push(HistoryCommand::Ocr {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                if ui.button(i18n::t("history.qr")).clicked() {
                    commands.push(HistoryCommand::Qr {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                ui.separator();
                if ui.button(i18n::t("history.detail.open_file")).clicked() {
                    commands.push(HistoryCommand::OpenFile {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                if ui.button(i18n::t("history.detail.reveal_file")).clicked() {
                    commands.push(HistoryCommand::RevealFile {
                        id: entry.id.clone(),
                    });
                    ui.close();
                }
                ui.separator();
            }
            let fav_key = if entry.favorite {
                "history.unfavorite"
            } else {
                "history.favorite"
            };
            if ui.button(i18n::t(fav_key)).clicked() {
                commands.push(HistoryCommand::SetFavorite {
                    id: entry.id.clone(),
                    favorite: !entry.favorite,
                });
                ui.close();
            }
            if ui.button(i18n::t("history.delete")).clicked() {
                view.confirm = Some(Confirm {
                    kind: ConfirmKind::Delete,
                    id: Some(entry.id.clone()),
                    ids: Vec::new(),
                });
                view.confirm_focus = true;
                view.dirty = true;
                ui.close();
            }
        });
        card_response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(&formatted.title);
    });
}

fn caption(
    ui: &mut Ui,
    rect: Rect,
    entry: &HistoryEntryView,
    time: &str,
    query: &str,
    tools_enabled: bool,
) {
    let palette = Palette::from_ui(ui);
    let mode = entry
        .mode
        .as_deref()
        .and_then(mode_label_key)
        .filter(|_| tools_enabled)
        .map(i18n::t);
    let snippet = entry
        .ocr_text
        .as_deref()
        .filter(|_| !query.trim().is_empty())
        .and_then(|text| ocr_match_snippet(text, query));
    let (title, color) = if entry.image_missing {
        (i18n::t("history.image_missing"), palette.danger)
    } else if let Some(hit) = snippet {
        (hit, palette.accent)
    } else if !entry.note.trim().is_empty() {
        (entry.note.clone(), palette.ink)
    } else {
        (mode.unwrap_or_else(|| time.to_owned()), palette.ink)
    };
    let dims = format!("{} × {}", entry.width, entry.height);
    let meta = if title == time {
        dims
    } else {
        format!("{time}  ·  {dims}")
    };
    let painter = ui.painter().clone();
    let line = |text: String, size, fg, offset| {
        let mut job =
            egui::text::LayoutJob::simple_singleline(text, egui::FontId::proportional(size), fg);
        job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
        let galley = painter.layout_job(job);
        painter.galley(rect.min + vec2(0.0, offset), galley, fg);
    };
    if entry.image_missing {
        let mut warning = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::top_down(Align::Min)),
        );
        warning.add(
            egui::Label::new(RichText::new(title).size(13.0).color(color))
                .truncate()
                .selectable(false),
        );
    } else {
        line(title, 13.5, color, 0.0);
    }
    if rect.height() > 30.0 {
        line(meta, 11.5, palette.muted, 21.0);
    }
}

fn compact_overlay_icon(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    enabled: bool,
    tint: Option<Color32>,
) -> egui::Response {
    let palette = Palette::from_ui(ui);
    ui.add_enabled(enabled, |ui: &mut Ui| {
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), label)
        });
        let active = response.hovered() || response.has_focus();
        if active {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(12), palette.accent_soft);
        }
        let color = if !enabled {
            palette.muted.gamma_multiply(0.5)
        } else if let Some(t) = tint {
            t
        } else if active {
            palette.accent
        } else {
            palette.ink
        };
        design::paint(ui, icon, rect.center(), Vec2::splat(14.0), color);
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(label)
    })
}

fn paint_thumbnail_stage(
    ui: &mut Ui,
    rect: Rect,
    entry: &HistoryEntryView,
    slot: Option<ThumbSlot>,
) {
    let palette = Palette::from_ui(ui);
    match slot {
        Some(ThumbSlot::Ready(texture)) => {
            let tex_size = texture.resolution_vec2();
            let scale = (rect.width() / tex_size.x.max(1.0))
                .min(rect.height() / tex_size.y.max(1.0));
            let fit = tex_size * scale;
            let img_rect = Rect::from_center_size(rect.center(), fit);
            ui.painter().image(
                texture.id(),
                img_rect,
                Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        Some(ThumbSlot::Missing) => {
            paint_missing_thumb(ui, rect, palette);
        }
        None if entry.thumb_missing => {
            paint_missing_thumb(ui, rect, palette);
        }
        Some(ThumbSlot::Pending) | None => {
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(rect)
                    .layout(Layout::centered_and_justified(egui::Direction::TopDown)),
                |ui| {
                    ui.add(egui::Spinner::new().size(18.0));
                },
            );
        }
    }
}

fn paint_missing_thumb(ui: &mut Ui, rect: Rect, palette: Palette) {
    let text = i18n::t("history.thumb_missing");
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect.shrink(8.0))
            .layout(Layout::centered_and_justified(egui::Direction::TopDown)),
        |ui| {
            ui.add(
                egui::Label::new(RichText::new(text).small().color(palette.muted))
                    .selectable(false),
            );
        },
    );
}

fn detail_drawer(
    ui: &mut Ui,
    view: &mut HistoryView,
    entry_idx: usize,
    now: u64,
    commands: &mut Vec<HistoryCommand>,
) {
    let entry = view.entries[entry_idx].clone();
    let palette = Palette::from_ui(ui);
    let formatted = time::format_millis(entry.created_at, now, i18n::current());

    Frame::new()
        .fill(palette.card)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height((ui.available_height()).max(100.0));

            // 顶栏：标题 + 收藏 + 更多操作菜单 + 关闭详情抽屉
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::t("history.detail.title"))
                        .size(16.0)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if design::icon_button(ui, "close", &i18n::t("history.detail.close")).clicked()
                    {
                        view.selected = None;
                        view.reconcile_detail_full();
                        view.dirty = true;
                    }
                    let more_btn =
                        design::icon_button(ui, "more", &i18n::t("history.detail.more"));
                    egui::Popup::menu(&more_btn)
                        .id(Id::unique(("cropmark-history-detail-more", entry.id.as_str())))
                        .show(|ui| {
                            ui.set_min_width(176.0);
                            if !entry.image_missing {
                                if ui.button(i18n::t("history.detail.quick_save")).clicked() {
                                    commands.push(HistoryCommand::QuickSave {
                                        id: entry.id.clone(),
                                    });
                                    ui.close();
                                }
                                if ui.button(i18n::t("history.detail.copy_file")).clicked() {
                                    commands.push(HistoryCommand::CopyFile {
                                        id: entry.id.clone(),
                                    });
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button(i18n::t("history.ocr")).clicked() {
                                    commands.push(HistoryCommand::Ocr {
                                        id: entry.id.clone(),
                                    });
                                    ui.close();
                                }
                                if ui.button(i18n::t("history.qr")).clicked() {
                                    commands.push(HistoryCommand::Qr {
                                        id: entry.id.clone(),
                                    });
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button(i18n::t("history.detail.open_file")).clicked() {
                                    commands.push(HistoryCommand::OpenFile {
                                        id: entry.id.clone(),
                                    });
                                    ui.close();
                                }
                                if ui.button(i18n::t("history.detail.reveal_file")).clicked() {
                                    commands.push(HistoryCommand::RevealFile {
                                        id: entry.id.clone(),
                                    });
                                    ui.close();
                                }
                                ui.separator();
                            }
                            if ui
                                .button(
                                    RichText::new(i18n::t("history.delete")).color(palette.danger),
                                )
                                .clicked()
                            {
                                view.confirm = Some(Confirm {
                                    kind: ConfirmKind::Delete,
                                    id: Some(entry.id.clone()),
                                    ids: Vec::new(),
                                });
                                view.confirm_focus = true;
                                view.dirty = true;
                                ui.close();
                            }
                        });
                    favorite_button(ui, &entry, commands);
                });
            });
            ui.add_space(10.0);

            egui::ScrollArea::vertical()
                .id_salt(("cropmark-history-detail", entry.id.as_str()))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // 大图预览舞台（无框浅底；单击再编辑，按住拖动 >=6px 直接拖出文件）
                    let stage_w = ui.available_width().max(120.0);
                    let stage_h = (stage_w * 0.56)
                        .min((ui.available_height() - 180.0).max(80.0))
                        .clamp(80.0, 180.0);
                    let stage_sense = if entry.image_missing {
                        Sense::hover()
                    } else {
                        Sense::click_and_drag()
                    };
                    let (stage_rect, stage_resp) =
                        ui.allocate_exact_size(vec2(stage_w, stage_h), stage_sense);
                    if !entry.image_missing {
                        stage_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::accesskit::Role::Button,
                                ui.is_enabled(),
                                i18n::t("history.reedit"),
                            )
                        });
                    }
                    ui.painter().rect_filled(
                        stage_rect,
                        CornerRadius::same(10),
                        palette.panel,
                    );
                    if !entry.image_missing && stage_resp.has_focus() {
                        ui.painter().rect_stroke(
                            stage_rect,
                            CornerRadius::same(10),
                            Stroke::new(1.5, palette.accent),
                            StrokeKind::Inside,
                        );
                    }
                    let full_slot = view
                        .detail_full
                        .as_ref()
                        .filter(|(id, slot)| id == &entry.id && matches!(slot, ThumbSlot::Ready(_)))
                        .map(|(_, slot)| slot.clone());
                    let slot = full_slot.or_else(|| view.thumbs.get_and_touch(&entry.id));
                    paint_thumbnail_stage(ui, stage_rect.shrink(6.0), &entry, slot);
                    if !entry.image_missing {
                        if stage_resp.drag_started() {
                            if let Some(pos) =
                                ui.input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()))
                            {
                                view.drag_out_origin = Some((entry.id.clone(), pos));
                                view.drag_out_triggered = false;
                            }
                        }
                        if stage_resp.dragged() && !view.drag_out_triggered {
                            if let (Some((ref drag_id, origin)), Some(curr)) = (
                                view.drag_out_origin.as_ref(),
                                ui.input(|i| i.pointer.interact_pos()),
                            ) {
                                if drag_id == &entry.id && origin.distance(curr) >= 6.0 {
                                    view.drag_out_triggered = true;
                                    commands.push(HistoryCommand::DragOut {
                                        id: entry.id.clone(),
                                    });
                                }
                            }
                        }
                        if !ui.input(|i| i.pointer.primary_down()) {
                            view.drag_out_origin = None;
                            view.drag_out_triggered = false;
                        }
                        if stage_resp.clicked() {
                            commands.push(HistoryCommand::Reedit {
                                id: entry.id.clone(),
                            });
                        }
                        stage_resp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(format!(
                                "{} · {}",
                                i18n::t("history.reedit"),
                                i18n::t("history.detail.drag_out")
                            ));
                    }

                    if entry.image_missing {
                        ui.add_space(8.0);
                        design::status_badge(
                            ui,
                            &i18n::t("history.image_missing"),
                            BadgeTone::Danger,
                        );
                    }

                    ui.add_space(10.0);

                    // 4 项高频主动作（复制为主按钮，其余无框轻按钮）
                    let gap = 8.0;
                    let size = vec2((ui.available_width() - gap) * 0.5, 32.0);
                    ui.add_enabled_ui(!entry.image_missing, |ui| {
                        ui.spacing_mut().item_spacing = vec2(gap, gap);
                        let mut action =
                            |ui: &mut Ui, icon, key, command: fn(String) -> HistoryCommand| {
                                if design::action_sized(
                                    ui,
                                    icon,
                                    &i18n::t(key),
                                    icon == "copy",
                                    size,
                                )
                                .clicked()
                                {
                                    commands.push(command(entry.id.clone()));
                                }
                            };
                        ui.horizontal(|ui| {
                            action(ui, "copy", "history.copy", |id| HistoryCommand::Copy { id });
                            action(ui, "save", "history.detail.save", |id| {
                                HistoryCommand::Save { id }
                            });
                        });
                        ui.horizontal(|ui| {
                            action(ui, "pin", "history.pin", |id| HistoryCommand::Pin { id });
                            action(ui, "edit", "history.reedit", |id| HistoryCommand::Reedit {
                                id,
                            });
                        });
                    });

                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(8.0);

                    // 扁平元信息排布（去嵌套框与收藏保护角标）
                    ui.spacing_mut().item_spacing.y = 5.0;
                    let dims = i18n::tp(
                        "preview.zoom.dimensions",
                        &[
                            ("width", &entry.width.to_string()),
                            ("height", &entry.height.to_string()),
                        ],
                    );
                    let dims_value = match entry.file_size {
                        Some(size) => format!("{dims} · {}", crate::updates::format_bytes(size)),
                        None => dims,
                    };
                    meta_row(ui, &i18n::t("history.detail.resolution"), &dims_value, None);
                    if view.tools_enabled {
                        if let Some(mode_key) = entry.mode.as_deref().and_then(mode_label_key) {
                            meta_row(
                                ui,
                                &i18n::t("history.detail.mode"),
                                &i18n::t(mode_key),
                                None,
                            );
                        }
                    }
                    meta_row(
                        ui,
                        &i18n::t("history.detail.time"),
                        &formatted.label,
                        Some(&formatted.title),
                    );

                    // 扁平 OCR 摘录（左强调色细竖线轻引用，去外框盒）
                    if let Some(ocr_text) = entry.ocr_text.as_deref().filter(|t| !t.is_empty()) {
                        let snippet = ocr_match_snippet(ocr_text, &view.note_query).unwrap_or_else(
                            || {
                                let preview: String = ocr_text.chars().take(120).collect();
                                if ocr_text.chars().count() > 120 {
                                    format!("{preview}…")
                                } else {
                                    preview
                                }
                            },
                        );
                        ui.add_space(10.0);
                        let response = Frame::new()
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                            .inner_margin(egui::Margin {
                                left: 10,
                                right: 0,
                                top: 2,
                                bottom: 2,
                            })
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(i18n::t("history.detail.ocr_excerpt"))
                                            .size(11.5)
                                            .strong()
                                            .color(palette.muted),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if design::icon_button(
                                            ui,
                                            "copy",
                                            &i18n::t("preview.ocr_panel.copy_all"),
                                        )
                                        .clicked()
                                        {
                                            commands.push(HistoryCommand::CopyOcrText {
                                                text: ocr_text.to_string(),
                                            });
                                        }
                                    });
                                });
                                ui.add_space(2.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(snippet).size(12.5).color(palette.ink),
                                    )
                                    .wrap(),
                                );
                            })
                            .response;
                        let bar_rect = Rect::from_min_max(
                            response.rect.left_top() + vec2(0.0, 2.0),
                            egui::pos2(response.rect.left() + 2.5, response.rect.bottom() - 2.0),
                        );
                        ui.painter().rect_filled(
                            bar_rect,
                            CornerRadius::same(1),
                            palette.accent.gamma_multiply(0.65),
                        );
                    }

                    // 内联备注编辑（保留 IME 组合保护）
                    if view.tools_enabled {
                        ui.add_space(12.0);
                        let note_label = ui.label(
                            RichText::new(i18n::t("history.note_label"))
                                .size(12.5)
                                .strong()
                                .color(palette.muted),
                        );
                        note_editor(ui, view, &entry, note_label.id, commands);
                    }
                });
        });
}

fn meta_row(ui: &mut Ui, label: &str, value: &str, tip: Option<&str>) {
    let palette = Palette::from_ui(ui);
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(palette.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let resp = ui.label(RichText::new(value).size(12.5).color(palette.ink));
            if let Some(tip) = tip {
                resp.on_hover_text(tip);
            }
        });
    });
}

fn favorite_button(ui: &mut Ui, entry: &HistoryEntryView, commands: &mut Vec<HistoryCommand>) {
    let palette = Palette::from_ui(ui);
    let label = if entry.favorite {
        i18n::t("history.unfavorite")
    } else {
        i18n::t("history.favorite")
    };
    let response = design::icon_button(ui, "star", &label);
    if entry.favorite {
        design::paint(
            ui,
            "star",
            response.rect.center(),
            Vec2::splat(18.0),
            palette.favorite,
        );
    }
    if response.clicked() {
        commands.push(HistoryCommand::SetFavorite {
            id: entry.id.clone(),
            favorite: !entry.favorite,
        });
    }
}

fn note_editor(
    ui: &mut Ui,
    view: &mut HistoryView,
    entry: &HistoryEntryView,
    label_id: Id,
    commands: &mut Vec<HistoryCommand>,
) {
    let palette = Palette::from_ui(ui);
    let id = Id::unique(("cropmark-history-note", entry.id.as_str()));

    let mut draft = view
        .note_drafts
        .get(&entry.id)
        .cloned()
        .unwrap_or_else(|| entry.note.clone());
    let focused = ui.memory(|m| m.has_focus(id));
    let still_selected = view.selected.as_deref() == Some(entry.id.as_str());
    let was_composing = focused
        && still_selected
        && view.note_ime_composing
        && view.note_ime_entry.as_deref() == Some(entry.id.as_str());
    // R8: 输入法组合期间与提交同帧的 Enter/Esc 属于选词确认，须在 TextEdit 之前消费，
    // 防止单行 TextEdit 自行 surrender_focus 提前结束备注编辑。
    let (ime_active, next_composing) = if focused && still_selected {
        ui.input(|input| crate::ui::preview::advance_ime_composing(was_composing, &input.events))
    } else {
        (false, false)
    };
    if focused && ime_active {
        let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Enter));
        let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
    }
    let response = Frame::new()
        .fill(palette.panel)
        .stroke(if focused {
            Stroke::new(1.5, palette.accent)
        } else {
            Stroke::NONE
        })
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.add(
                TextEdit::singleline(&mut draft)
                    .id(id)
                    .hint_text(i18n::t("history.note_placeholder"))
                    .font(egui::FontId::proportional(13.0))
                    .frame(Frame::NONE)
                    .margin(0)
                    .char_limit(NOTE_MAX_CHARS)
                    .desired_width(f32::INFINITY),
            )
            .labelled_by(label_id)
        })
        .inner;

    let focus_moved_elsewhere = ui.memory(|m| m.focused()).is_some_and(|other| other != id);
    let blur_by_user = response.clicked_elsewhere() || focus_moved_elsewhere;
    if focused && still_selected && !response.has_focus() && !blur_by_user && ime_active {
        response.request_focus();
    }
    let keep_composing = still_selected
        && !blur_by_user
        && (response.has_focus() || (focused && ime_active))
        && next_composing;
    view.note_ime_composing = keep_composing;
    view.note_ime_entry = keep_composing.then(|| entry.id.clone());

    let enter =
        response.has_focus() && !ime_active && ui.input(|input| input.key_pressed(Key::Enter));
    if enter {
        response.surrender_focus();
    }
    let mut save = None;
    if (!ime_active || blur_by_user) && (response.lost_focus() || enter) {
        let normalized = normalize_note(&draft);
        draft = normalized.clone();
        if normalized != entry.note {
            save = Some(normalized);
        }
        view.dirty = true;
    }
    if draft == entry.note && !response.has_focus() {
        view.note_drafts.remove(&entry.id);
    } else {
        view.note_drafts.insert(entry.id.clone(), draft.clone());
    }
    if let Some(note) = save {
        commands.push(HistoryCommand::SetNote {
            id: entry.id.clone(),
            note,
        });
    }
    if draft.chars().count() >= NOTE_MAX_CHARS {
        ui.label(
            RichText::new(i18n::tp(
                "history.note_limit",
                &[("max", &NOTE_MAX_CHARS.to_string())],
            ))
            .small()
            .color(palette.warning),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;

    fn sample_payload() -> HistoryListPayload {
        HistoryListPayload {
            entries: vec![
                HistoryEntryView {
                    id: "h-1".into(),
                    created_at: 1_700_000_100_000,
                    width: 800,
                    height: 600,
                    thumb_missing: false,
                    image_missing: false,
                    mode: Some("region".into()),
                    favorite: false,
                    note: String::new(),
                    file_size: Some(4096),
                    ocr_text: None,
                    ocr_indexed: true,
                },
                HistoryEntryView {
                    id: "h-2".into(),
                    created_at: 1_700_000_200_000,
                    width: 640,
                    height: 480,
                    thumb_missing: false,
                    image_missing: false,
                    mode: Some("window".into()),
                    favorite: false,
                    note: String::new(),
                    file_size: Some(2048),
                    ocr_text: None,
                    ocr_indexed: true,
                },
            ],
            notice: None,
            tools_enabled: true,
            pending_undo: Some(PendingUndoPayload {
                kind: "delete".into(),
                count: 1,
                expires_at: u64::MAX,
            }),
        }
    }

    #[test]
    fn history_shortcuts_select_all_undo_and_space_quicklook_releases_full_texture() {
        let mut view = HistoryView::from_payload(sample_payload(), 20);
        view.selected = Some("h-1".into());
        let mut harness = Harness::builder()
            .with_size(Vec2::new(960.0, 640.0))
            .with_step_dt(0.05)
            .with_context_setup(|ctx| ctx.set_fonts(crate::ui::fonts::font_definitions().0))
            .build_ui_state(
                |ui, st: &mut (HistoryView, Vec<HistoryCommand>)| {
                    if let HistoryOutcome::Commands(cmds) = history_ui(ui, &mut st.0) {
                        st.1.extend(cmds);
                    }
                },
                (view, Vec::new()),
            );
        harness.run_steps(2);

        // 1. Cmd/Ctrl+A 全选当前筛选结果
        harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::A);
        harness.run_steps(2);
        assert_eq!(harness.state().0.selected_ids.len(), 2);

        // 2. Cmd/Ctrl+Z 在撤销条存活期间发出 HistoryCommand::Undo
        harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::Z);
        harness.run_steps(2);
        assert!(harness.state().1.contains(&HistoryCommand::Undo));

        // 3. Space 打开 QuickLook 大图预览，再按 Space 关闭并立即释放 detail_full 纹理
        harness.key_press(Key::Space);
        harness.run_steps(2);
        assert!(harness.state().0.quicklook_open);
        harness.state_mut().0.detail_full = Some(("h-1".into(), ThumbSlot::Pending));
        harness.key_press(Key::Space);
        harness.run_steps(2);
        assert!(!harness.state().0.quicklook_open);
        assert!(
            harness.state().0.detail_full.is_none(),
            "closing QuickLook must release full-resolution texture slot"
        );
    }
}


