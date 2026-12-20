//! 原生历史窗口（R8）。
//!
//! 列表、缩略图、收藏、备注、复制/保存/贴图/再编辑、删除撤销、上限淘汰与
//! 空/加载/错误状态都在这一个视图里；磁盘语义仍由 [`crate::history`]
//! 完成，视图只负责展示与把用户动作转成 [`HistoryCommand`]。
//!
//! 索引与缩略图的读取在单独线程执行：首帧先显示加载态，索引回来后整表
//! 重绘；缩略图按条目异步取回并缓存为 egui 纹理。这样打开历史窗口不会
//! 在 UI 线程上做磁盘 IO，也不会因一次性解码十几张 PNG 卡住首帧。

mod time;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::ui::design;
use egui::{Align, Id, Key, Layout, RichText, Sense, TextEdit, Ui, Vec2};

use crate::capture::buffer::{decode_png, Frame};
use crate::history::{
    self, HistoryEntryView, HistoryListPayload, PendingUndoPayload, NOTE_MAX_CHARS,
};
use crate::i18n;
use crate::settings::StoredSettings;

/// 结果反馈与旧壳共享的自动隐藏时长（ADR-2）。
const STATUS_HIDE: Duration = Duration::from_millis(3_600);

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
            Self::All => "history.filter.all",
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
            Self::All => "history.filter.all",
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
    Save { id: String },
    Pin { id: String },
    Reedit { id: String },
    SetFavorite { id: String, favorite: bool },
    SetNote { id: String, note: String },
    Delete { id: String },
    Clear,
    Undo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryOutcome {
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
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Confirm {
    kind: ConfirmKind,
    id: Option<String>,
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

enum IoRequest {
    Load { dir: PathBuf, limit: u32 },
    Thumb { dir: PathBuf, id: String },
}

enum IoResponse {
    Loaded(Box<HistoryListPayload>),
    Thumb {
        id: String,
        frame: Result<Frame, String>,
    },
}

/// 单线程 IO 服务：索引与缩略图按请求顺序读取，结果回到 UI 线程再建纹理。
struct IoService {
    requests: Sender<IoRequest>,
    responses: Receiver<IoResponse>,
    loading: bool,
    requested_thumbs: HashSet<String>,
}

impl IoService {
    fn start() -> Option<Self> {
        let (requests, request_rx) = mpsc::channel::<IoRequest>();
        let (response_tx, responses) = mpsc::channel::<IoResponse>();
        std::thread::Builder::new()
            .name("cropmark-history-io".to_owned())
            .spawn(move || {
                for request in request_rx {
                    match request {
                        IoRequest::Load { dir, limit } => {
                            let _ = history::prune_to_limit(&dir, limit);
                            let payload = history::list_payload(&dir);
                            if response_tx
                                .send(IoResponse::Loaded(Box::new(payload)))
                                .is_err()
                            {
                                break;
                            }
                        }
                        IoRequest::Thumb { dir, id } => {
                            let frame = history::read_thumbnail(&dir, &id).and_then(|bytes| {
                                decode_png(&bytes).map_err(|error| error.user_message())
                            });
                            if response_tx.send(IoResponse::Thumb { id, frame }).is_err() {
                                break;
                            }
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
        })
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

    fn poll(&mut self) -> Vec<IoResponse> {
        let mut responses = Vec::new();
        while let Ok(response) = self.responses.try_recv() {
            match &response {
                IoResponse::Loaded(_) => self.loading = false,
                IoResponse::Thumb { id, .. } => {
                    self.requested_thumbs.remove(id);
                }
            }
            responses.push(response);
        }
        responses
    }
}

/// 历史窗口状态。`entries` 是磁盘索引的当前快照；筛选、备注草稿与撤销条
/// 都只存在于视图里，不写回索引。
pub struct HistoryView {
    pub entries: Vec<HistoryEntryView>,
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
    pub focused: Option<Id>,
    focus_search: bool,
    limit: u32,
    dir: PathBuf,
    io: Option<IoService>,
    loaded: bool,
    reload_requested: bool,
    confirm: Option<Confirm>,
    confirm_focus: bool,
    note_drafts: HashMap<String, String>,
    thumbs: HashMap<String, ThumbSlot>,
    status: Option<Status>,
    dirty: bool,
}

impl HistoryView {
    /// 生产构造：索引与缩略图从本机历史目录异步加载。
    pub fn new(settings: &StoredSettings) -> Self {
        let dir = history::history_dir();
        let io = IoService::start();
        let mut view = Self {
            entries: Vec::new(),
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
            focused: None,
            focus_search: false,
            limit: settings.history.limit,
            dir,
            io,
            loaded: false,
            reload_requested: false,
            confirm: None,
            confirm_focus: false,
            note_drafts: HashMap::new(),
            thumbs: HashMap::new(),
            status: None,
            dirty: false,
        };
        // 线程创建失败（极端资源不足）时退化为同步加载，窗口仍可用。
        if view.io.is_none() {
            view.loading = true;
            view.apply_payload(history::list_payload(&view.dir));
        }
        view
    }

    /// 测试/嵌入用构造：直接注入一份列表快照，不触碰磁盘。
    pub fn from_payload(payload: HistoryListPayload, limit: u32) -> Self {
        let mut view = Self {
            entries: Vec::new(),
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
            focused: None,
            focus_search: false,
            limit,
            dir: PathBuf::new(),
            io: None,
            loaded: true,
            reload_requested: false,
            confirm: None,
            confirm_focus: false,
            note_drafts: HashMap::new(),
            thumbs: HashMap::new(),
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

    pub fn apply_payload(&mut self, payload: HistoryListPayload) {
        self.entries = payload.entries;
        let current: HashSet<_> = self.entries.iter().map(|entry| entry.id.as_str()).collect();
        self.thumbs.retain(|id, _| current.contains(id.as_str()));
        self.notice = payload.notice;
        self.pending_undo = payload.pending_undo;
        self.tools_enabled = payload.tools_enabled;
        self.loading = false;
        self.load_error = None;
        self.loaded = true;
        // 已保存的备注与草稿一致时丢弃草稿，避免行重建后显示旧值。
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
        self.dirty = true;
    }

    /// 请求后台重新读取索引（窗口唤回、重新聚焦或上限变化）。
    pub fn request_reload(&mut self) {
        if self.io.is_some() {
            self.loading = true;
            self.reload_requested = true;
            self.dirty = true;
        } else if !self.dir.as_os_str().is_empty() {
            self.apply_payload(history::list_payload(&self.dir));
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
                IoResponse::Loaded(payload) => self.apply_payload(*payload),
                IoResponse::Thumb { id, frame } => {
                    let slot = match frame {
                        Ok(frame) => Ok(thumb_texture(ctx, &id, &frame)),
                        Err(_) => Err(()),
                    };
                    let slot = match slot {
                        Ok(texture) => ThumbSlot::Ready(texture),
                        Err(()) => ThumbSlot::Missing,
                    };
                    if let Some(pending) = self.thumbs.get_mut(&id) {
                        *pending = slot;
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn ensure_thumbnail(&mut self, entry: &HistoryEntryView) {
        if self.thumbs.contains_key(&entry.id) || entry.thumb_missing {
            return;
        }
        let Some(io) = self.io.as_mut() else {
            return;
        };
        io.request_thumb(self.dir.clone(), entry.id.clone());
        self.thumbs.insert(entry.id.clone(), ThumbSlot::Pending);
    }

    /// 当前筛选 + 收藏置顶后的条目（克隆后渲染，避免与备注草稿的可变借用冲突）。
    pub fn visible_entries(&self, now: u64) -> Vec<HistoryEntryView> {
        let mut visible: Vec<HistoryEntryView> = self
            .entries
            .iter()
            .filter(|entry| {
                if !self.tools_enabled {
                    return true;
                }
                time::within_range(entry.created_at, self.time_range, now)
                    && self
                        .mode_filter
                        .token()
                        .is_none_or(|mode| entry.mode.as_deref() == Some(mode))
                    && (!self.favorites_only || entry.favorite)
                    && note_matches(&entry.note, &self.note_query)
            })
            .cloned()
            .collect();
        if self.tools_enabled {
            visible.sort_by(|left, right| {
                right
                    .favorite
                    .cmp(&left.favorite)
                    .then_with(|| right.created_at.cmp(&left.created_at))
            });
        }
        visible
    }

    fn filters_active(&self) -> bool {
        self.time_range != TimeRange::All
            || self.mode_filter != ModeFilter::All
            || self.favorites_only
            || !self.note_query.trim().is_empty()
    }
}

fn thumb_texture(ctx: &egui::Context, id: &str, frame: &Frame) -> egui::TextureHandle {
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

fn note_matches(note: &str, query: &str) -> bool {
    let needle = query.trim().to_lowercase();
    needle.is_empty() || note.to_lowercase().contains(&needle)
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

fn sidebar(ui: &mut Ui, view: &mut HistoryView) {
    design::sidebar_wash(ui);
    ui.horizontal(|ui| {
        ui.add_space(5.0);
        design::brand(ui);
    });
    ui.add_space(12.0);
    let height = (ui.available_height() - 46.0).max(50.0);
    egui::ScrollArea::vertical()
        .max_height(height)
        .show(ui, |ui| {
            if !view.tools_enabled {
                return;
            }
            ui.spacing_mut().item_spacing.y = 3.0;
            let all = !view.filters_active();
            if design::nav(ui, "history", &i18n::t("history.filter.all"), all, 36.0).clicked() {
                clear_filters(view);
            }
            let count = view.entries.iter().filter(|entry| entry.favorite).count();
            let favorites = design::nav(
                ui,
                "star",
                &i18n::t("history.filter.favorites"),
                view.favorites_only,
                36.0,
            );
            ui.painter().text(
                favorites.rect.right_center() - egui::vec2(12.0, 0.0),
                egui::Align2::RIGHT_CENTER,
                count.to_string(),
                egui::FontId::proportional(12.0),
                ui.visuals().weak_text_color(),
            );
            if favorites.clicked() {
                view.favorites_only = !view.favorites_only;
                view.dirty = true;
            }
            ui.add_space(12.0);
            ui.label(
                RichText::new(i18n::t("history.filter.time_label"))
                    .small()
                    .weak(),
            );
            for range in [
                TimeRange::Today,
                TimeRange::SevenDays,
                TimeRange::ThirtyDays,
            ] {
                let selected = view.time_range == range;
                if design::nav(ui, "", &i18n::t(range.key()), selected, 32.0).clicked() {
                    view.time_range = if selected { TimeRange::All } else { range };
                    view.dirty = true;
                }
            }
            ui.add_space(12.0);
            ui.label(
                RichText::new(i18n::t("history.filter.mode_label"))
                    .small()
                    .weak(),
            );
            for (mode, icon) in [
                (ModeFilter::Region, "capture"),
                (ModeFilter::Window, "window"),
                (ModeFilter::Fullscreen, "full"),
                (ModeFilter::Long, "long"),
            ] {
                let selected = view.mode_filter == mode;
                if design::nav(ui, icon, &i18n::t(mode.key()), selected, 34.0).clicked() {
                    view.mode_filter = if selected { ModeFilter::All } else { mode };
                    view.dirty = true;
                }
            }
        });
    ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
        if ui
            .add_enabled(!view.entries.is_empty(), |ui: &mut Ui| {
                design::action(ui, "trash", &i18n::t("history.clear"), false)
            })
            .clicked()
        {
            view.confirm = Some(Confirm {
                kind: ConfirmKind::Clear,
                id: None,
            });
            view.confirm_focus = true;
            view.dirty = true;
        }
    });
}

pub fn history_ui(ui: &mut Ui, view: &mut HistoryView) -> HistoryOutcome {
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
    let mut close = handle_keys(ui, view, &now);

    egui::Panel::left("cropmark-history-sidebar")
        .exact_size(if ui.available_width() < 790.0 {
            180.0
        } else {
            212.0
        })
        .frame(
            egui::Frame::new()
                .fill(ui.visuals().window_fill)
                .inner_margin(egui::Margin::symmetric(14, 20)),
        )
        .resizable(false)
        .show(ui, |ui| sidebar(ui, view));

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(ui.visuals().extreme_bg_color)
                .inner_margin(egui::Margin::symmetric(24, 22)),
        )
        .show(ui, |ui| {
            content(ui, view, now, &mut commands, &mut close);
        });

    // Index reloads keep the old list on screen. Poll even when no spinner is visible.
    if view
        .io
        .as_ref()
        .is_some_and(|io| io.loading || !io.requested_thumbs.is_empty())
    {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    }
    if let Some(deadline) = view.status.as_ref().and_then(|status| status.until) {
        ui.ctx()
            .request_repaint_after(deadline.saturating_duration_since(Instant::now()));
    }
    view.focused = ui.ctx().memory(|memory| memory.focused());

    if close {
        return HistoryOutcome::Close;
    }
    if commands.is_empty() {
        HistoryOutcome::None
    } else {
        HistoryOutcome::Commands(commands)
    }
}

fn handle_keys(ui: &mut Ui, view: &mut HistoryView, now: &u64) -> bool {
    let mut close = false;
    if ui.ctx().text_edit_focused() {
        return false;
    }

    if ui.input(|input| input.key_pressed(Key::Escape)) {
        if view.confirm.take().is_some() {
            view.dirty = true;
        } else {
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

    let visible = view.visible_entries(*now);
    if visible.is_empty() {
        view.selected = None;
        return close;
    }
    let mut step = 0i64;
    if ui.input(|input| input.key_pressed(Key::ArrowDown)) {
        step = 1;
    } else if ui.input(|input| input.key_pressed(Key::ArrowUp)) {
        step = -1;
    }
    if step != 0 {
        let current = view
            .selected
            .as_ref()
            .and_then(|id| visible.iter().position(|entry| &entry.id == id));
        let next = match current {
            Some(index) => (index as i64 + step).clamp(0, visible.len() as i64 - 1) as usize,
            None if step > 0 => 0,
            None => visible.len() - 1,
        };
        let id = visible[next].id.clone();
        view.selected = Some(id);
        view.dirty = true;
    }
    close
}

fn content(
    ui: &mut Ui,
    view: &mut HistoryView,
    now: u64,
    commands: &mut Vec<HistoryCommand>,
    close: &mut bool,
) {
    toolbar(ui, view, now, close);

    if let Some(notice) = view.notice.clone() {
        ui.colored_label(ui.visuals().warn_fg_color, notice);
    }
    if let Some(error) = view.load_error.clone() {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    if let Some(status) = &view.status {
        let color = if status.error {
            ui.visuals().error_fg_color
        } else {
            ui.visuals().weak_text_color()
        };
        ui.colored_label(color, &status.text);
    }

    confirm_bar(ui, view, commands);
    undo_bar(ui, view, now, commands);

    let visible = view.visible_entries(now);
    for entry in &visible {
        view.ensure_thumbnail(entry);
    }

    if view.loading && !view.loaded {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new());
            ui.label(i18n::t("history.loading"));
        });
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        return;
    }

    if visible.is_empty() {
        ui.add_space(((ui.available_height() - 218.0) * 0.44).max(0.0));
        ui.vertical_centered(|ui| {
            if ui.available_height() > 215.0 {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(200.0, 144.0), Sense::hover());
                crate::ui::design::paint(
                    ui,
                    "landscape",
                    rect.center(),
                    rect.size(),
                    egui::Color32::WHITE,
                );
                ui.add_space(8.0);
            }
            if view.entries.is_empty() {
                ui.label(
                    RichText::new(i18n::t("history.empty"))
                        .size(19.0)
                        .variation("wght", 625.0),
                );
                ui.label(RichText::new(i18n::t("history.empty_hint")).weak());
            } else {
                ui.label(i18n::t("history.filter.empty"));
            }
        });
        return;
    }

    egui::ScrollArea::vertical()
        .id_salt("cropmark-history-list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut group: Option<&'static str> = None;
            for entry in &visible {
                let key =
                    time::group_key(entry.created_at, now, entry.favorite, view.tools_enabled);
                if group != Some(key) {
                    group = Some(key);
                    ui.add_space(6.0);
                    ui.label(RichText::new(i18n::t(key)).strong());
                }
                entry_row(ui, view, entry, now, commands);
            }
        });

    if view.pending_undo.is_some() {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
}

fn toolbar(ui: &mut Ui, view: &mut HistoryView, now: u64, close: &mut bool) {
    let count = if view.tools_enabled && view.filters_active() {
        i18n::tp(
            "history.count_filtered",
            &[
                ("count", &view.visible_entries(now).len().to_string()),
                ("total", &view.entries.len().to_string()),
            ],
        )
    } else {
        i18n::tp(
            "history.count",
            &[("count", &view.entries.len().to_string())],
        )
    };
    let narrow = ui.available_width() < 465.0;
    let search = |ui: &mut Ui, view: &mut HistoryView| {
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
                .size(25.0)
                .variation("wght", 625.0),
        );
        ui.label(RichText::new(count).size(13.0).weak());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if design::icon_button(ui, "close", &i18n::t("history.close")).clicked() {
                *close = true;
            }
            if view.tools_enabled && !narrow {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width().min(245.0), 32.0),
                    Layout::top_down(Align::Min),
                    |ui| search(ui, view),
                );
            }
        });
    });
    if view.tools_enabled {
        if narrow {
            search(ui, view);
        }
        if view.filters_active() && ui.button(i18n::t("history.filter.clear")).clicked() {
            clear_filters(view);
        }
    }
    ui.add_space(8.0);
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
    ui.group(|ui| {
        ui.horizontal_wrapped(|ui| {
            let text = match confirm.kind {
                ConfirmKind::Delete => i18n::t("history.confirm_delete"),
                ConfirmKind::Clear => i18n::t("history.confirm_clear"),
            };
            ui.label(text);
            let cancel = ui.button(i18n::t("history.cancel"));
            if view.confirm_focus {
                cancel.request_focus();
                view.confirm_focus = false;
            }
            if cancel.clicked() {
                view.confirm = None;
                view.dirty = true;
            }
            let accept_label = match confirm.kind {
                ConfirmKind::Delete => i18n::t("history.confirm_delete_accept"),
                ConfirmKind::Clear => i18n::t("history.confirm_clear_accept"),
            };
            if ui.button(accept_label).clicked() {
                match confirm.kind {
                    ConfirmKind::Delete => {
                        if let Some(id) = confirm.id.clone() {
                            commands.push(HistoryCommand::Delete { id });
                        }
                    }
                    ConfirmKind::Clear => {
                        view.note_drafts.clear();
                        commands.push(HistoryCommand::Clear);
                    }
                }
                view.confirm = None;
                view.dirty = true;
            }
        });
    });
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
    ui.group(|ui| {
        ui.horizontal_wrapped(|ui| {
            let key = if pending.kind == "clear" {
                "history.undo.cleared"
            } else {
                "history.undo.deleted"
            };
            ui.label(i18n::tp(key, &[("count", &pending.count.to_string())]));
            if ui.button(i18n::t("history.undo.action")).clicked() {
                commands.push(HistoryCommand::Undo);
            }
            ui.add(
                egui::ProgressBar::new(remaining as f32 / history::UNDO_WINDOW_MS as f32)
                    .desired_width(160.0),
            );
        });
    });
    ui.ctx()
        .request_repaint_after(Duration::from_millis(remaining.min(200)));
}

fn entry_row(
    ui: &mut Ui,
    view: &mut HistoryView,
    entry: &HistoryEntryView,
    now: u64,
    commands: &mut Vec<HistoryCommand>,
) {
    ui.push_id(("cropmark-history-row", entry.id.as_str()), |ui| {
        let selected = view.selected.as_deref() == Some(entry.id.as_str());
        let row = design::sheet(ui)
            .inner_margin(egui::Margin::symmetric(15, 12))
            .fill(if selected {
                ui.visuals().widgets.active.weak_bg_fill
            } else {
                ui.visuals().window_fill
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    thumbnail(ui, view, entry, commands);
                    ui.add_space(3.0);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 5.0;
                        let formatted = time::format_millis(entry.created_at, now, i18n::current());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(formatted.label)
                                    .size(15.0)
                                    .variation("wght", 610.0),
                            )
                            .on_hover_text(&formatted.title);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                favorite_button(ui, entry, commands)
                            });
                        });
                        let mut detail = vec![i18n::tp(
                            "preview.zoom.dimensions",
                            &[
                                ("width", &entry.width.to_string()),
                                ("height", &entry.height.to_string()),
                            ],
                        )];
                        if view.tools_enabled {
                            if let Some(key) = entry.mode.as_deref().and_then(mode_label_key) {
                                detail.push(i18n::t(key));
                            }
                        }
                        ui.label(RichText::new(detail.join(" · ")).size(13.0).weak());
                        if entry.image_missing {
                            ui.colored_label(
                                ui.visuals().error_fg_color,
                                i18n::t("history.image_missing"),
                            );
                        }
                        if view.tools_enabled {
                            note_editor(ui, view, entry, commands);
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for (icon, key, command) in [
                                (
                                    "copy",
                                    "history.copy",
                                    HistoryCommand::Copy {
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
                                (
                                    "save",
                                    "preview.action.save",
                                    HistoryCommand::Save {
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
                            ] {
                                let response = ui
                                    .add_enabled(!entry.image_missing, |ui: &mut Ui| {
                                        design::icon_button(ui, icon, &i18n::t(key))
                                    });
                                if response.clicked() {
                                    commands.push(command);
                                }
                            }
                            ui.separator();
                            if design::icon_button(ui, "trash", &i18n::t("history.delete"))
                                .clicked()
                            {
                                view.confirm = Some(Confirm {
                                    kind: ConfirmKind::Delete,
                                    id: Some(entry.id.clone()),
                                });
                                view.confirm_focus = true;
                                view.dirty = true;
                            }
                        });
                    });
                });
            });
        if selected
            && !ui.ctx().text_edit_focused()
            && ui.input(|i| i.key_pressed(Key::ArrowUp) || i.key_pressed(Key::ArrowDown))
        {
            row.response.scroll_to_me(None);
        }
    });
}

fn favorite_button(ui: &mut Ui, entry: &HistoryEntryView, commands: &mut Vec<HistoryCommand>) {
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
            egui::Color32::from_rgb(244, 161, 26),
        );
    }
    if response.clicked() {
        commands.push(HistoryCommand::SetFavorite {
            id: entry.id.clone(),
            favorite: !entry.favorite,
        });
    }
}

fn thumbnail(
    ui: &mut Ui,
    view: &mut HistoryView,
    entry: &HistoryEntryView,
    commands: &mut Vec<HistoryCommand>,
) {
    let slot = view.thumbs.get(&entry.id).cloned();
    let width = (ui.available_width() * 0.30).clamp(90.0, 178.0);
    let thumb_size = Vec2::new(width, 118.0);
    ui.allocate_ui_with_layout(
        thumb_size,
        Layout::centered_and_justified(egui::Direction::TopDown),
        |ui| match slot {
            Some(ThumbSlot::Ready(texture)) => {
                let response = ui.add(
                    egui::Image::from_texture(&texture)
                        .fit_to_exact_size(
                            texture.resolution_vec2()
                                * (thumb_size / texture.resolution_vec2()).min_elem(),
                        )
                        .corner_radius(6)
                        .sense(Sense::click()),
                );
                ui.ctx().accesskit_node_builder(response.id, |node| {
                    node.set_label(i18n::t("history.reedit"));
                });
                if response.clicked() && !entry.image_missing {
                    commands.push(HistoryCommand::Reedit {
                        id: entry.id.clone(),
                    });
                }
            }
            Some(ThumbSlot::Pending) => {
                ui.add(egui::Spinner::new());
            }
            Some(ThumbSlot::Missing) => {
                ui.label(
                    RichText::new(i18n::t("history.thumb_missing"))
                        .small()
                        .weak(),
                );
            }
            None if entry.thumb_missing => {
                ui.label(
                    RichText::new(i18n::t("history.thumb_missing"))
                        .small()
                        .weak(),
                );
            }
            None => {
                ui.add(egui::Spinner::new());
            }
        },
    );
}

fn note_editor(
    ui: &mut Ui,
    view: &mut HistoryView,
    entry: &HistoryEntryView,
    commands: &mut Vec<HistoryCommand>,
) {
    let id = Id::unique(("cropmark-history-note", entry.id.as_str()));

    let mut draft = view
        .note_drafts
        .get(&entry.id)
        .cloned()
        .unwrap_or_else(|| entry.note.clone());
    let response = ui.add(
        TextEdit::singleline(&mut draft)
            .id(id)
            .hint_text(i18n::t("history.note_placeholder"))
            .font(egui::FontId::proportional(13.0))
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::symmetric(0, 4))
            .char_limit(NOTE_MAX_CHARS)
            .desired_width(f32::INFINITY),
    );
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(i18n::t("history.note_label"))
    });

    let enter = response.has_focus() && ui.input(|input| input.key_pressed(Key::Enter));
    if enter {
        response.surrender_focus();
    }
    let mut save = None;
    if response.lost_focus() || enter {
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
            .color(ui.visuals().warn_fg_color),
        );
    }
}

#[cfg(test)]
mod tests;
