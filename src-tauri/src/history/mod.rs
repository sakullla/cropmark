//! 本地截图历史(R2,ADR-2;R7,ADR-8)。
//!
//! 截图完成后在 `app_data_dir/history/` 保留最近记录:
//! - `index.json`:schemaVersion + 条目列表(新→旧),原子写(临时文件+rename);
//! - `<id>.png`:原始帧 PNG;
//! - `<id>.thumb.png`:最长边约 320px 的缩略图;
//! - `pending-delete.json`:R6 限时撤销标记。删除/清空先把条目移出索引、
//!   文件原地保留并落标记(含完整条目元数据与截止时间),8 秒内可整体撤销;
//!   到期线程、退出与启动兜底统一走 `sweep_pending` 终结标记并删除文件。
//!   后到操作为准:新删除/清空会先终结既有标记,旧批不可再撤销。
//!
//! 索引 v2 为每条增加 `mode`(region/window/fullscreen/long)、`favorite`、`note`。
//! 读取更低版本时按默认值在内存中升级(无模式、未收藏、空备注),下次写入才落成 v2;
//! 高于当前版本仍走不支持提示,不猜测结构。筛选、收藏置顶与备注检索只改变展示,
//! 不改变删除、清空与按时间淘汰的语义。
//!
//! 写入与缩略图生成在 `spawn_blocking` 中执行,不阻塞完成路径;按设置上限
//! 淘汰最旧记录。索引损坏或缩略图缺失时列表降级可用并给出可理解状态,
//! 数据只保存在本机,不上传。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::capture::buffer::{decode_png, encode_png, fit_display, resize_rgba, Frame};
use crate::i18n;

/// 历史窗口标签:与 capabilities 的 windows 清单和隐藏清单保持同源。
pub const HISTORY_WINDOW: &str = crate::capture::ui::HISTORY;
/// 索引 schema 版本。v3 新增 `ocrText`/`ocrIndexed`/`fileSize`；低于此版本可读并在下次写入时升级；高于此版本不支持。
pub const SCHEMA_VERSION: u32 = 3;
/// 单条历史 OCR 索引文本字符上限，防止超大长图撑大 `index.json`。
pub const OCR_TEXT_MAX_CHARS: usize = 4_000;
/// 缩略图最长边(px)。
pub const THUMB_MAX_EDGE: u32 = 320;
/// 备注最大字符数(按 Unicode 标量值,不是字节)。
pub const NOTE_MAX_CHARS: usize = 500;
/// R6:删除/清空后的限时撤销窗口(毫秒),窗口内条目文件原地保留。
pub const UNDO_WINDOW_MS: u64 = 8_000;
/// 可筛选的采集模式 token,与文件名模板 `{mode}` 保持同一套稳定英文值。
const MODE_TOKENS: [&str; 4] = ["region", "window", "fullscreen", "long"];

const INDEX_FILE: &str = "index.json";
const INDEX_TMP_FILE: &str = "index.json.tmp";
const PENDING_FILE: &str = "pending-delete.json";
const PENDING_TMP_FILE: &str = "pending-delete.json.tmp";
const THUMB_SUFFIX: &str = ".thumb.png";

/// 索引读改写互斥:写入、删除、清空与裁剪都在此锁内完成。
static STORE_LOCK: Mutex<()> = Mutex::new(());
/// 记录 id 的同毫秒序号,避免同一毫秒内多条记录互相覆盖。
static ID_SEQ: AtomicU64 = AtomicU64::new(0);
/// pending-delete 批 id 的同毫秒序号。
static PENDING_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: String,
    pub created_at: u64,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub file_name: String,
    pub thumb_name: String,
    /// 采集模式 token。旧索引没有该字段,仅在「全部模式」下展示。
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default)]
    pub note: String,
    /// R6: 离线 OCR 提取的精简全文，供本地全文搜图匹配。
    #[serde(default)]
    pub ocr_text: Option<String>,
    /// R6: 是否已完成离线 OCR 索引（无文字截图也会置 `true` 避免反复重扫）。
    #[serde(default)]
    pub ocr_indexed: bool,
    /// R8/R9: 主图片文件体积（字节），减少列表加载时锁内冗余 stat 调用。
    #[serde(default)]
    pub file_size: Option<u64>,
}

/// 索引加载状态:`Missing` 属正常空状态,其余情况在列表顶部给出说明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexState {
    Ready,
    Missing,
    Corrupted,
    Unsupported,
}

/// 历史目录磁盘占用与索引治理统计（R6/R8）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryDiskStats {
    pub total_bytes: u64,
    pub entry_count: usize,
    pub indexed_count: usize,
    pub orphan_files: usize,
    pub orphan_bytes: u64,
}

/// 列表条目视图:预计算文件缺失标记、文件体积与 OCR 索引文本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntryView {
    pub id: String,
    pub created_at: u64,
    pub width: u32,
    pub height: u32,
    pub thumb_missing: bool,
    pub image_missing: bool,
    /// 未知或缺失模式为 `None`,前端仅在「全部模式」中显示。
    pub mode: Option<String>,
    pub favorite: bool,
    pub note: String,
    pub file_size: Option<u64>,
    pub ocr_text: Option<String>,
    pub ocr_indexed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryListPayload {
    pub entries: Vec<HistoryEntryView>,
    pub notice: Option<String>,
    /// R9:历史检索与收藏/备注去门控常开,固定为 true;字段保留供前端沿用
    /// 同一列表布局契约。
    pub tools_enabled: bool,
    /// R6:当前可撤销的删除/清空批;无标记或已过窗口时为 `None`。
    pub pending_undo: Option<PendingUndoPayload>,
}

/// 前端撤销条视图:操作种类、条数与截止时间(毫秒),用于文案与剩余时长。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingUndoPayload {
    /// `delete`(单条)或 `clear`(清空批量)。
    pub kind: String,
    pub count: usize,
    pub expires_at: u64,
}

/// R6:限时撤销标记。条目元数据整体入批,撤销时原样回索引(含收藏/备注);
/// `deadline` 为 Unix 毫秒,过期后只允许终结不允许恢复。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingDelete {
    id: String,
    kind: String,
    deadline: u64,
    entries: Vec<HistoryEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredIndex {
    schema_version: u32,
    entries: Vec<HistoryEntry>,
}

fn lock_store() -> std::sync::MutexGuard<'static, ()> {
    STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 历史目录:沿用 0.3.48 的 `app_data_dir/history/`;路径来自进程上下文,
/// 未安装上下文(测试/极早期)时退回临时目录,与旧实现一致。
pub fn history_dir() -> PathBuf {
    crate::context::get()
        .map(|ctx| ctx.paths.history_dir())
        .unwrap_or_else(|| std::env::temp_dir().join("cropmark").join("history"))
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

/// 新条目排前:时间倒序,同毫秒保持插入顺序。收藏置顶只在展示层处理。
fn sort_entries(entries: &mut [HistoryEntry]) {
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.created_at));
}

/// 只接受稳定模式 token;空白、未知值与缺失都视为无模式。
fn normalize_mode(mode: Option<&str>) -> Option<String> {
    let token = mode?.trim();
    MODE_TOKENS
        .iter()
        .copied()
        .find(|known| *known == token)
        .map(str::to_string)
}

/// 备注按单行保存:换行与制表符折成空格,去掉其他控制字符,并截断到上限。
fn sanitize_note(note: &str) -> String {
    let mut cleaned = String::new();
    let mut count = 0usize;
    for ch in note.chars() {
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

fn sanitize_ocr_text(text: &str) -> Option<String> {
    let mut cleaned = String::new();
    let mut count = 0usize;
    let mut last_was_space = false;
    for ch in text.chars() {
        if count >= OCR_TEXT_MAX_CHARS {
            break;
        }
        let ch = match ch {
            '\r' | '\t' => ' ',
            '\n' => ' ',
            c if c.is_control() => continue,
            c => c,
        };
        if ch.is_whitespace() {
            if !last_was_space && !cleaned.is_empty() {
                cleaned.push(' ');
                count += 1;
                last_was_space = true;
            }
        } else {
            cleaned.push(ch);
            count += 1;
            last_was_space = false;
        }
    }
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn normalize_entry(mut entry: HistoryEntry) -> HistoryEntry {
    entry.mode = normalize_mode(entry.mode.as_deref());
    entry.note = sanitize_note(&entry.note);
    entry.ocr_text = entry.ocr_text.as_deref().and_then(sanitize_ocr_text);
    entry
}

fn load_index(dir: &Path) -> (Vec<HistoryEntry>, IndexState) {
    match fs::read_to_string(dir.join(INDEX_FILE)) {
        Err(_) => (Vec::new(), IndexState::Missing),
        Ok(text) => match serde_json::from_str::<StoredIndex>(&text) {
            // 当前版本与更低版本都能读。低版本缺的字段由 serde 默认值补上,
            // 本次读取不回写;下一次 record/delete/prune/收藏/备注写入才落成 v2。
            Ok(index) if index.schema_version <= SCHEMA_VERSION => {
                let mut entries: Vec<HistoryEntry> =
                    index.entries.into_iter().map(normalize_entry).collect();
                sort_entries(&mut entries);
                (entries, IndexState::Ready)
            }
            Ok(_) => (Vec::new(), IndexState::Unsupported),
            Err(_) => (Vec::new(), IndexState::Corrupted),
        },
    }
}

fn write_index(dir: &Path, entries: &[HistoryEntry]) -> Result<(), String> {
    let index = StoredIndex {
        schema_version: SCHEMA_VERSION,
        entries: entries.to_vec(),
    };
    let text = serde_json::to_string_pretty(&index).map_err(|error| error.to_string())?;
    let tmp = dir.join(INDEX_TMP_FILE);
    fs::write(&tmp, text).map_err(|error| {
        i18n::tp(
            "error.history.write_index",
            &[("error", &error.to_string())],
        )
    })?;
    fs::rename(&tmp, dir.join(INDEX_FILE)).map_err(|error| {
        i18n::tp(
            "error.history.rename_index",
            &[("error", &error.to_string())],
        )
    })
}

fn index_notice(state: IndexState) -> Option<String> {
    match state {
        IndexState::Ready | IndexState::Missing => None,
        IndexState::Corrupted => Some(i18n::t("error.history.corrupted")),
        IndexState::Unsupported => Some(i18n::t("error.history.unsupported")),
    }
}

// --- R6:限时撤销(pending-delete)-----------------------------------------

fn pending_path(dir: &Path) -> PathBuf {
    dir.join(PENDING_FILE)
}

/// 读取标记;缺失或结构损坏都视作无待撤销批(损坏标记由 sweep 兜底清掉)。
fn load_pending(dir: &Path) -> Option<PendingDelete> {
    let text = fs::read_to_string(pending_path(dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 落一批待删除条目:文件原地保留,标记原子写(临时文件+rename)。
/// 失败时调用方负责回退到立即删除语义,不留索引外文件。
fn stage_pending(
    dir: &Path,
    kind: &str,
    entries: Vec<HistoryEntry>,
) -> Result<PendingDelete, String> {
    let pending = PendingDelete {
        id: format!(
            "pending-{}-{}",
            now_millis(),
            PENDING_SEQ.fetch_add(1, Ordering::Relaxed)
        ),
        kind: kind.to_string(),
        deadline: now_millis().saturating_add(UNDO_WINDOW_MS),
        entries,
    };
    let text = serde_json::to_string_pretty(&pending).map_err(|error| error.to_string())?;
    let tmp = dir.join(PENDING_TMP_FILE);
    fs::write(&tmp, text).map_err(|error| {
        i18n::tp(
            "error.history.write_index",
            &[("error", &error.to_string())],
        )
    })?;
    fs::rename(&tmp, pending_path(dir)).map_err(|error| {
        i18n::tp(
            "error.history.rename_index",
            &[("error", &error.to_string())],
        )
    })?;
    Ok(pending)
}

/// 终结当前标记:删除批内条目文件与标记本身。调用方必须已持有 STORE_LOCK。
fn finalize_pending_locked(dir: &Path) {
    if let Some(pending) = load_pending(dir) {
        for entry in &pending.entries {
            remove_entry_files(dir, entry);
        }
    }
    let _ = fs::remove_file(pending_path(dir));
    let _ = fs::remove_file(dir.join(PENDING_TMP_FILE));
}

/// 若存在已过期的待撤销批，则终结并删除其对应文件（返回 `true`）。
pub fn sweep_expired_pending(dir: &Path) -> bool {
    let Some(pending) = load_pending(dir) else {
        return false;
    };
    if now_millis() < pending.deadline {
        return false;
    }
    let _guard = lock_store();
    if let Some(current) = load_pending(dir) {
        if now_millis() >= current.deadline {
            finalize_pending_locked(dir);
            return true;
        }
    }
    false
}

/// 在后台清理旧进程残留。若本次运行已经暂存过删除，旧批已被替换，
/// 此时不能提前终结用户刚得到的撤销机会。
pub fn sweep_on_startup() {
    let dir = history_dir();
    std::thread::spawn(move || {
        let _guard = lock_store();
        if PENDING_SEQ.load(Ordering::Relaxed) == 0 {
            finalize_pending_locked(&dir);
        }
    });
}

/// 启动/退出兜底(R6):终结异常退出遗留的 pending-delete,条目与文件最终
/// 删除,重启后不复活。启动侧由后台线程调用,不在启动路径同步做历史 IO。
pub fn sweep_pending(dir: &Path) {
    let _guard = lock_store();
    finalize_pending_locked(dir);
}

/// 撤销最近一次删除/清空:窗口内把批内条目(含收藏/备注等元数据)原样
/// 回索引,文件未动即完整回原位。无标记或已过期返回 `false`(过期时顺带
/// 终结标记)。同一 id 已被新记录占位时跳过该条,不覆盖新数据。
pub fn undo_pending_delete(dir: &Path) -> Result<bool, String> {
    let _guard = lock_store();
    let Some(pending) = load_pending(dir) else {
        return Ok(false);
    };
    if now_millis() >= pending.deadline {
        finalize_pending_locked(dir);
        return Ok(false);
    }
    let (mut entries, state) = load_index(dir);
    match state {
        IndexState::Corrupted => return Err(i18n::t("error.history.corrupted")),
        IndexState::Unsupported => return Err(i18n::t("error.history.unsupported")),
        IndexState::Ready | IndexState::Missing => {}
    }
    for entry in pending.entries {
        if !entries.iter().any(|existing| existing.id == entry.id) {
            entries.push(entry);
        }
    }
    sort_entries(&mut entries);
    write_index(dir, &entries)?;
    let _ = fs::remove_file(pending_path(dir));
    let _ = fs::remove_file(dir.join(PENDING_TMP_FILE));
    Ok(true)
}

fn thumbnail_png(frame: &Frame) -> Result<Vec<u8>, String> {
    let (width, height) = fit_display(frame.width, frame.height, THUMB_MAX_EDGE);
    let resized = resize_rgba(frame, width, height).map_err(|error| error.user_message())?;
    encode_png(&resized).map_err(|error| error.user_message())
}

fn next_entry_id(dir: &Path, now_millis: u64) -> String {
    loop {
        let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("{now_millis}-{seq}");
        if !dir.join(format!("{id}.png")).exists()
            && !dir.join(format!("{id}{THUMB_SUFFIX}")).exists()
        {
            return id;
        }
    }
}

/// 条目已按新→旧排列；`favorite == true` 条目受保护不计入自动淘汰配额（R1/R8），
/// 仅对非收藏条目按 `limit` 限制数量，超出时从最旧的非收藏条目开始淘汰。
/// 即使收藏条目数量达到或超过 `limit`，新写入的普通截图仍保留至最多 `limit` 条。
fn trim_entries(entries: &mut Vec<HistoryEntry>, limit: u32) -> Vec<HistoryEntry> {
    let limit = limit.max(1) as usize;
    let non_favorite_count = entries.iter().filter(|entry| !entry.favorite).count();
    if non_favorite_count <= limit {
        return Vec::new();
    }
    let mut excess = non_favorite_count - limit;
    let mut kept = Vec::with_capacity(entries.len());
    let mut removed = Vec::new();
    for entry in entries.drain(..).rev() {
        if excess > 0 && !entry.favorite {
            removed.push(entry);
            excess -= 1;
        } else {
            kept.push(entry);
        }
    }
    kept.reverse();
    removed.reverse();
    *entries = kept;
    removed
}

fn remove_entry_files(dir: &Path, entry: &HistoryEntry) {
    // 旧索引或删除标记损坏时，清理范围仍然限于历史目录内的图片。
    for name in [&entry.file_name, &entry.thumb_name] {
        let path = Path::new(name);
        if path.file_name() == Some(path.as_os_str()) && name.ends_with(".png") {
            let _ = fs::remove_file(dir.join(path));
        }
    }
}

/// 写入一条记录:PNG 与缩略图都编码完成后才进入索引临界区;索引写入失败
/// 时回滚新文件,淘汰的旧文件在索引更新成功后删除,避免索引引用缺失文件。
/// `precomputed_png` 为完成路径已编码的同像素 PNG(字节级相同),传入时跳过
/// 第二次编码;无现成编码(如工作区静默完成)时回退现场编码。
pub fn record_frame(
    dir: &Path,
    frame: &Frame,
    limit: u32,
    created_at: u64,
    mode: Option<&str>,
    precomputed_png: Option<&[u8]>,
) -> Result<HistoryEntry, String> {
    let encoded;
    let png: &[u8] = match precomputed_png {
        Some(png) => png,
        None => {
            encoded = encode_png(frame).map_err(|error| error.user_message())?;
            &encoded
        }
    };
    let thumb = thumbnail_png(frame)?;
    let _guard = lock_store();
    fs::create_dir_all(dir)
        .map_err(|error| i18n::tp("error.history.create_dir", &[("error", &error.to_string())]))?;
    let (mut entries, _) = load_index(dir);
    let id = next_entry_id(dir, created_at);
    let entry = HistoryEntry {
        id: id.clone(),
        created_at,
        width: frame.width,
        height: frame.height,
        scale: frame.scale,
        file_name: format!("{id}.png"),
        thumb_name: format!("{id}{THUMB_SUFFIX}"),
        mode: normalize_mode(mode),
        favorite: false,
        note: String::new(),
        ocr_text: None,
        ocr_indexed: false,
        file_size: Some(png.len() as u64),
    };
    fs::write(dir.join(&entry.file_name), png).map_err(|error| {
        i18n::tp(
            "error.history.write_image",
            &[("error", &error.to_string())],
        )
    })?;
    fs::write(dir.join(&entry.thumb_name), &thumb).map_err(|error| {
        i18n::tp(
            "error.history.write_thumb",
            &[("error", &error.to_string())],
        )
    })?;
    entries.insert(0, entry.clone());
    // 系统时间回拨也不破坏"淘汰最旧"语义。
    sort_entries(&mut entries);
    let removed = trim_entries(&mut entries, limit);
    if let Err(error) = write_index(dir, &entries) {
        remove_entry_files(dir, &entry);
        return Err(error);
    }
    for old in &removed {
        remove_entry_files(dir, old);
    }
    log::info!(
        "history wrote id={} bytes={} size={}x{} mode={}",
        entry.id,
        png.len(),
        entry.width,
        entry.height,
        entry.mode.as_deref().unwrap_or("-")
    );
    Ok(entry)
}

/// 上限调低后立即裁剪最旧记录;索引更新成功才删文件。
pub fn prune_to_limit(dir: &Path, limit: u32) -> Result<(), String> {
    let _guard = lock_store();
    let (mut entries, _) = load_index(dir);
    let removed = trim_entries(&mut entries, limit);
    if removed.is_empty() {
        return Ok(());
    }
    write_index(dir, &entries)?;
    for entry in &removed {
        remove_entry_files(dir, entry);
    }
    Ok(())
}

/// 单次目录扫描获得文件名与字节大小映射（在 `STORE_LOCK` 之外执行，消除锁内 2*N 次冗余 stat，R9）。
fn scan_dir_files(dir: &Path) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    let Ok(read) = fs::read_dir(dir) else {
        return map;
    };
    for item in read.flatten() {
        let Ok(meta) = item.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if let Some(name) = item.file_name().to_str() {
            map.insert(name.to_owned(), meta.len());
        }
    }
    map
}

pub fn list_views(dir: &Path) -> (Vec<HistoryEntryView>, Option<String>) {
    let (entries, state) = {
        let _guard = lock_store();
        load_index(dir)
    };
    let files = scan_dir_files(dir);
    let views = entries
        .into_iter()
        .map(|entry| {
            let thumb_missing = !files.contains_key(&entry.thumb_name);
            let disk_size = files.get(&entry.file_name).copied();
            let image_missing = disk_size.is_none();
            HistoryEntryView {
                id: entry.id,
                created_at: entry.created_at,
                width: entry.width,
                height: entry.height,
                thumb_missing,
                image_missing,
                mode: entry.mode,
                favorite: entry.favorite,
                note: entry.note,
                file_size: disk_size.or(entry.file_size),
                ocr_text: entry.ocr_text,
                ocr_indexed: entry.ocr_indexed,
            }
        })
        .collect();
    (views, index_notice(state))
}

/// 一条列表快照:条目、索引降级说明与当前可撤销批。顺手终结已过期的待撤销批。
pub(crate) fn list_payload(dir: &Path) -> HistoryListPayload {
    let _ = sweep_expired_pending(dir);
    let (entries, notice) = list_views(dir);
    let pending_undo = load_pending(dir)
        .filter(|pending| now_millis() < pending.deadline)
        .map(|pending| PendingUndoPayload {
            kind: pending.kind,
            count: pending.entries.len(),
            expires_at: pending.deadline,
        });
    HistoryListPayload {
        entries,
        notice,
        tools_enabled: true,
        pending_undo,
    }
}

/// 统计历史目录的总磁盘占用、已索引条目数以及失效/孤立缓存文件数（R8）。
pub fn disk_usage(dir: &Path) -> HistoryDiskStats {
    let (entries, pending) = {
        let _guard = lock_store();
        let (entries, _) = load_index(dir);
        let pending = load_pending(dir).filter(|p| now_millis() < p.deadline);
        (entries, pending)
    };
    let mut referenced: HashSet<String> = HashSet::new();
    referenced.insert(INDEX_FILE.to_string());
    referenced.insert(PENDING_FILE.to_string());
    for entry in &entries {
        referenced.insert(entry.file_name.clone());
        referenced.insert(entry.thumb_name.clone());
    }
    if let Some(pending) = pending {
        for entry in &pending.entries {
            referenced.insert(entry.file_name.clone());
            referenced.insert(entry.thumb_name.clone());
        }
    }
    let files = scan_dir_files(dir);
    let mut total_bytes = 0u64;
    let mut orphan_files = 0usize;
    let mut orphan_bytes = 0u64;
    for (name, len) in files {
        total_bytes = total_bytes.saturating_add(len);
        if !referenced.contains(&name) {
            orphan_files += 1;
            orphan_bytes = orphan_bytes.saturating_add(len);
        }
    }
    let indexed_count = entries.iter().filter(|e| e.ocr_indexed).count();
    HistoryDiskStats {
        total_bytes,
        entry_count: entries.len(),
        indexed_count,
        orphan_files,
        orphan_bytes,
    }
}

/// 清理历史目录中的失效/孤立文件与已过期撤销残留（绝不触碰有效索引与活跃撤销批文件）。
pub fn cleanup_orphans(dir: &Path) -> Result<(usize, u64), String> {
    let _guard = lock_store();
    if let Some(pending) = load_pending(dir) {
        if now_millis() >= pending.deadline {
            finalize_pending_locked(dir);
        }
    }
    let (entries, state) = load_index(dir);
    if matches!(state, IndexState::Corrupted | IndexState::Unsupported) {
        return Err(index_notice(state).unwrap_or_else(|| i18n::t("error.history.corrupted")));
    }
    let mut referenced: HashSet<String> = HashSet::new();
    referenced.insert(INDEX_FILE.to_string());
    referenced.insert(PENDING_FILE.to_string());
    for entry in &entries {
        referenced.insert(entry.file_name.clone());
        referenced.insert(entry.thumb_name.clone());
    }
    if let Some(pending) = load_pending(dir) {
        for entry in &pending.entries {
            referenced.insert(entry.file_name.clone());
            referenced.insert(entry.thumb_name.clone());
        }
    }
    let mut removed_count = 0usize;
    let mut freed_bytes = 0u64;
    let Ok(read) = fs::read_dir(dir) else {
        return Ok((0, 0));
    };
    for item in read.flatten() {
        let path = item.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if referenced.contains(name) {
            continue;
        }
        let len = item.metadata().map(|m| m.len()).unwrap_or(0);
        if fs::remove_file(&path).is_ok() {
            removed_count += 1;
            freed_bytes = freed_bytes.saturating_add(len);
        }
    }
    Ok((removed_count, freed_bytes))
}

/// 返回指定条目的本地原图路径；文件缺失时返回可读错误（供打开文件 / 文件管理器显示使用）。
pub fn entry_file_path(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let _guard = lock_store();
    let entry = find_entry(dir, id)?;
    let path = dir.join(&entry.file_name);
    if path.is_file() {
        Ok(path)
    } else {
        Err(i18n::t("error.history.image_missing"))
    }
}

/// 批量导出选中历史条目到目标目录，遵循当前导出设置并自动避重名编号（R8）。
pub fn batch_export_entries(
    dir: &Path,
    ids: &[String],
    target_dir: &Path,
    export: &crate::settings::ExportSettings,
) -> Result<usize, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    fs::create_dir_all(target_dir).map_err(|error| error.to_string())?;
    let mut exported = 0usize;
    let format = export.last_format;
    let quality = export.quality.value();
    for id in ids {
        let Ok((entry, png)) = read_entry(dir, id) else {
            continue;
        };
        let Ok(mut frame) = decode_png(&png) else {
            continue;
        };
        frame.scale = entry.scale;
        let output = crate::export::prepare_export_frame(frame, export, true)?;
        let mode = match entry.mode.as_deref() {
            Some("region") => Some(crate::hotkeys::CaptureMode::Region),
            Some("window") => Some(crate::hotkeys::CaptureMode::Window),
            Some("fullscreen") => Some(crate::hotkeys::CaptureMode::Fullscreen),
            Some("long") => Some(crate::hotkeys::CaptureMode::LongCapture),
            _ => None,
        };
        let meta = crate::export::ExportSourceMeta::from_frame(&output);
        let relative = crate::export::suggested_relative_path(
            Some(target_dir),
            export,
            mode,
            crate::export::FileNaming::Preview,
            Some(&meta),
            format.extension(),
        );
        let candidate = crate::filename_template::safe_join_relative(target_dir, &relative)
            .unwrap_or_else(|| target_dir.join(crate::export::default_capture_file_name(format.extension())));
        if let Some(parent) = candidate.parent() {
            if parent != target_dir {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
        }
        let path = crate::filename_template::unique_path(&candidate);
        crate::export::write_export(&path, &output, format, quality)?;
        exported += 1;
    }
    if exported == 0 {
        return Err(i18n::t("error.history.image_missing"));
    }
    Ok(exported)
}

/// 返回最新一条尚未建立离线 OCR 文字索引且原图存在的历史条目（R6 后台空闲索引器用）。
pub fn next_unindexed_entry(dir: &Path) -> Option<HistoryEntry> {
    let entries = {
        let _guard = lock_store();
        let (entries, state) = load_index(dir);
        if matches!(state, IndexState::Corrupted | IndexState::Unsupported) {
            return None;
        }
        entries
    };
    entries
        .into_iter()
        .find(|entry| !entry.ocr_indexed && dir.join(&entry.file_name).is_file())
}

/// 写入单条历史的离线 OCR 索引文本（无文字时 `text = None`，同时标记 `ocr_indexed = true`）。
pub fn set_entry_ocr_text(dir: &Path, id: &str, text: Option<&str>) -> Result<(), String> {
    let cleaned = text.and_then(sanitize_ocr_text);
    update_entry(dir, id, move |entry| {
        entry.ocr_text = cleaned;
        entry.ocr_indexed = true;
    })
}

/// 标记全部历史条目待重新建立离线 OCR 索引（手动触发「补建文字索引」）。
pub fn reset_ocr_index_for_rebuild(dir: &Path) -> Result<usize, String> {
    let _guard = lock_store();
    let (mut entries, state) = load_index(dir);
    match state {
        IndexState::Corrupted => return Err(i18n::t("error.history.corrupted")),
        IndexState::Unsupported => return Err(i18n::t("error.history.unsupported")),
        IndexState::Missing => return Ok(0),
        IndexState::Ready => {}
    }
    let count = entries.len();
    for entry in &mut entries {
        entry.ocr_indexed = false;
    }
    if count > 0 {
        write_index(dir, &entries)?;
    }
    Ok(count)
}

/// 清空全部历史条目的离线 OCR 索引文本，并保持 `ocr_indexed = true` 避免清空后立即自动回填。
pub fn clear_ocr_index(dir: &Path) -> Result<usize, String> {
    let _guard = lock_store();
    let (mut entries, state) = load_index(dir);
    match state {
        IndexState::Corrupted => return Err(i18n::t("error.history.corrupted")),
        IndexState::Unsupported => return Err(i18n::t("error.history.unsupported")),
        IndexState::Missing => return Ok(0),
        IndexState::Ready => {}
    }
    let mut cleared = 0usize;
    for entry in &mut entries {
        if entry.ocr_text.take().is_some() || !entry.ocr_indexed {
            cleared += 1;
        }
        entry.ocr_indexed = true;
    }
    if cleared > 0 {
        write_index(dir, &entries)?;
    }
    Ok(cleared)
}

/// 最近 `max_count` 条有效历史摘要（供托盘/Dock「最近截图」子菜单使用，R8）。
pub fn recent_entries(dir: &Path, max_count: usize) -> Vec<HistoryEntry> {
    let entries = {
        let _guard = lock_store();
        load_index(dir).0
    };
    entries
        .into_iter()
        .filter(|e| dir.join(&e.file_name).is_file())
        .take(max_count)
        .collect()
}

fn find_entry(dir: &Path, id: &str) -> Result<HistoryEntry, String> {
    let (entries, _) = load_index(dir);
    entries
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| i18n::t("error.history.missing"))
}

fn friendly(error: crate::capture::error::CaptureError) -> String {
    let message = error.user_message();
    if message.is_empty() {
        i18n::t("error.history.failed")
    } else {
        message
    }
}

/// 再编辑用的原图帧:只读,不改索引或文件名。尺寸以 PNG 为准,缩放沿用索引。
pub fn load_entry_frame(dir: &Path, id: &str) -> Result<Frame, String> {
    let (entry, png) = read_entry(dir, id)?;
    let mut frame = decode_png(&png).map_err(friendly)?;
    frame.scale = entry.scale;
    Ok(frame)
}

/// 读取一条记录的原图(复制/贴图共用);文件缺失时报可理解错误。
pub fn read_entry(dir: &Path, id: &str) -> Result<(HistoryEntry, Vec<u8>), String> {
    let _guard = lock_store();
    let entry = find_entry(dir, id)?;
    let png =
        fs::read(dir.join(&entry.file_name)).map_err(|_| i18n::t("error.history.image_missing"))?;
    Ok((entry, png))
}

pub fn read_thumbnail(dir: &Path, id: &str) -> Result<Vec<u8>, String> {
    let _guard = lock_store();
    let entry = find_entry(dir, id)?;
    fs::read(dir.join(&entry.thumb_name)).map_err(|_| i18n::t("error.history.thumb_missing"))
}

/// 删除单条(R6):条目立即移出索引,文件原地保留并入 pending-delete 批,
/// 8 秒内可撤销;到期线程/退出/启动兜底负责最终删除。后到操作为准:既有
/// 待撤销批先被终结(文件删除)。记录已不存在时视作成功(幂等)。
pub fn delete_entry(dir: &Path, id: &str) -> Result<(), String> {
    let _guard = lock_store();
    let (mut entries, _) = load_index(dir);
    let Some(position) = entries.iter().position(|entry| entry.id == id) else {
        return Ok(());
    };
    let entry = entries.remove(position);
    finalize_pending_locked(dir);
    write_index(dir, &entries)?;
    match stage_pending(dir, "delete", vec![entry.clone()]) {
        Ok(_pending) => Ok(()),
        // 置标失败退回旧的立即删除语义:索引已不含该条,不能留索引外文件。
        Err(error) => {
            remove_entry_files(dir, &entry);
            Err(error)
        }
    }
}

/// 改一条的收藏或备注。不支持/损坏的索引不覆盖;成功写入即把低版本落成 v2。
fn update_entry(
    dir: &Path,
    id: &str,
    mutate: impl FnOnce(&mut HistoryEntry),
) -> Result<(), String> {
    let _guard = lock_store();
    let (mut entries, state) = load_index(dir);
    match state {
        IndexState::Corrupted => return Err(i18n::t("error.history.corrupted")),
        IndexState::Unsupported => return Err(i18n::t("error.history.unsupported")),
        IndexState::Ready | IndexState::Missing => {}
    }
    let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
        return Err(i18n::t("error.history.missing"));
    };
    mutate(entry);
    write_index(dir, &entries)
}

pub(crate) fn set_favorite(dir: &Path, id: &str, favorite: bool) -> Result<(), String> {
    update_entry(dir, id, |entry| entry.favorite = favorite)
}

/// 批量修改多条记录的收藏状态（R7）；不支持/损坏的索引不覆盖。
pub(crate) fn set_favorites(dir: &Path, ids: &[String], favorite: bool) -> Result<usize, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    let targets: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let _guard = lock_store();
    let (mut entries, state) = load_index(dir);
    match state {
        IndexState::Corrupted => return Err(i18n::t("error.history.corrupted")),
        IndexState::Unsupported => return Err(i18n::t("error.history.unsupported")),
        IndexState::Ready | IndexState::Missing => {}
    }
    let mut updated = 0usize;
    for entry in &mut entries {
        if targets.contains(entry.id.as_str()) {
            entry.favorite = favorite;
            updated += 1;
        }
    }
    if updated > 0 {
        write_index(dir, &entries)?;
    }
    Ok(updated)
}

/// 批量删除多条记录（R7）：复用 `PendingDelete` 8 秒撤销窗口，
/// 整体移出索引并保留原文件，窗口内一键撤销可完整恢复全部条目及元数据。
pub fn delete_entries(dir: &Path, ids: &[String]) -> Result<usize, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    let targets: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let _guard = lock_store();
    let (entries, _) = load_index(dir);
    let mut kept = Vec::with_capacity(entries.len());
    let mut removed = Vec::new();
    for entry in entries {
        if targets.contains(entry.id.as_str()) {
            removed.push(entry);
        } else {
            kept.push(entry);
        }
    }
    if removed.is_empty() {
        return Ok(0);
    }
    let count = removed.len();
    finalize_pending_locked(dir);
    write_index(dir, &kept)?;
    match stage_pending(dir, "delete", removed.clone()) {
        Ok(_pending) => Ok(count),
        Err(error) => {
            for entry in &removed {
                remove_entry_files(dir, entry);
            }
            Err(error)
        }
    }
}

pub(crate) fn set_note(dir: &Path, id: &str, note: &str) -> Result<(), String> {
    let note = sanitize_note(note);
    update_entry(dir, id, move |entry| entry.note = note)
}

/// 清空全部(R6):索引条目整体进入 pending-delete 批,文件原地保留待
/// 撤销;孤儿文件(索引损坏遗留等)仍立即删除;既有待撤销批先被终结
/// (后到操作为准)。索引移除成功、标记写入失败时退回旧的立即删除语义。
pub fn clear_entries(dir: &Path) -> Result<(), String> {
    let _guard = lock_store();
    finalize_pending_locked(dir);
    let (entries, _) = load_index(dir);
    let kept: HashSet<String> = entries
        .iter()
        .flat_map(|entry| [entry.file_name.clone(), entry.thumb_name.clone()])
        .collect();
    // 索引先移除:此窗口内崩溃只会留下孤儿文件,不会出现索引引用已删文件的
    // 降级视图;随后标记落盘,撤销依据才生效。
    match fs::remove_file(dir.join(INDEX_FILE)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(i18n::tp(
                "error.history.clear",
                &[("error", &error.to_string())],
            ))
        }
    }
    match fs::read_dir(dir) {
        Ok(read) => {
            for item in read.flatten() {
                let path = item.path();
                if path.is_file()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| !kept.contains(name))
                {
                    let _ = fs::remove_file(path);
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(i18n::tp(
                "error.history.clear",
                &[("error", &error.to_string())],
            ))
        }
    }
    if entries.is_empty() {
        return Ok(());
    }
    match stage_pending(dir, "clear", entries.clone()) {
        Ok(_pending) => Ok(()),
        Err(error) => {
            for entry in &entries {
                remove_entry_files(dir, entry);
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(dir: &Path, frame: &Frame, limit: u32, created_at: u64) -> Result<HistoryEntry, String> {
        record_frame(dir, frame, limit, created_at, None, None)
    }

    fn solid(width: u32, height: u32, color: [u8; 4]) -> Frame {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            rgba.extend_from_slice(&color);
        }
        Frame { width, height, rgba, scale: 1.0 }
    }

    #[test]
    fn history_persistence_retention_and_favorite_protection() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let mut hi_dpi = solid(800, 200, [255, 0, 0, 255]);
        hi_dpi.scale = 2.0;
        let first = record(root, &hi_dpi, 3, 1_000).unwrap();
        let thumb = decode_png(&fs::read(root.join(&first.thumb_name)).unwrap()).unwrap();
        assert_eq!((thumb.width, thumb.height), (320, 80));
        assert_eq!(first.scale, 2.0);

        // 收藏条目不受配额淘汰；即使收藏达到/超过上限，新截图仍被保留
        set_favorite(root, &first.id, true).unwrap();
        set_note(root, &first.id, "  keep\nme\t ").unwrap();
        let mut non_fav_ids = Vec::new();
        for i in 1..=5_u64 {
            let e = record(root, &solid(8, 8, [i as u8, 2, 3, 255]), 3, 1_000 + i).unwrap();
            assert!(root.join(&e.file_name).is_file());
            non_fav_ids.push(e.id);
        }
        let (entries, state) = load_index(root);
        assert_eq!(state, IndexState::Ready);
        assert_eq!(entries.len(), 4);
        assert!(entries.iter().any(|e| e.id == first.id && e.favorite && e.note == "keep me"));
        assert!(!entries.iter().any(|e| e.id == non_fav_ids[0]));
        assert!(entries.iter().any(|e| e.id == non_fav_ids[4]));

        // 显式清空会移除包括收藏在内的条目
        clear_entries(root).unwrap();
        sweep_pending(root);
        assert!(load_index(root).0.is_empty());
    }

    #[test]
    fn history_corruption_recovery_and_orphan_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(load_index(root).1, IndexState::Missing);

        // 损坏索引降级但不覆写，再次写入时重建
        fs::write(root.join(INDEX_FILE), "{broken").unwrap();
        assert_eq!(load_index(root).1, IndexState::Corrupted);
        assert!(set_favorite(root, "x", true).is_err());

        // 未来 schema 不 panic 且拒绝写入破坏
        fs::write(root.join(INDEX_FILE), r#"{"schemaVersion":99,"entries":[]}"#).unwrap();
        assert_eq!(load_index(root).1, IndexState::Unsupported);
        assert!(set_note(root, "x", "n").is_err());

        // v2 -> v3 升级、孤儿文件清理、以及路径逃逸防护
        let v2_json = r#"{"schemaVersion":2,"entries":[{"id":"v2-1","createdAt":10,"width":4,"height":4,"scale":1.0,"fileName":"v2-1.png","thumbName":"v2-1.thumb.png","mode":"region","favorite":false,"note":"legacy"}]}"#;
        fs::write(root.join(INDEX_FILE), v2_json).unwrap();
        let png = encode_png(&solid(4, 4, [10, 20, 30, 255])).unwrap();
        fs::write(root.join("v2-1.png"), &png).unwrap();
        fs::write(root.join("v2-1.thumb.png"), &png).unwrap();
        fs::write(root.join("orphan-garbage.png"), b"orphan").unwrap();

        let (entries, state) = load_index(root);
        assert_eq!(state, IndexState::Ready);
        assert_eq!(entries.len(), 1);
        let (removed, _) = cleanup_orphans(root).unwrap();
        assert!(removed >= 1 && !root.join("orphan-garbage.png").exists());

        let outside = dir.path().join("outside-keep.png");
        fs::write(&outside, b"keep").unwrap();
        let mut malicious = entries[0].clone();
        malicious.file_name = "../outside-keep.png".into();
        malicious.thumb_name = outside.to_string_lossy().into_owned();
        remove_entry_files(root, &malicious);
        assert!(outside.is_file());
    }

    #[test]
    fn history_delete_undo_and_ocr_search_index() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let entry = record_frame(root, &solid(8, 8, [1, 2, 3, 255]), 20, 1, Some("long"), None).unwrap();
        set_favorite(root, &entry.id, true).unwrap();
        set_note(root, &entry.id, "important").unwrap();

        // OCR 文本索引写入与读取
        assert_eq!(next_unindexed_entry(root).unwrap().id, entry.id);
        set_entry_ocr_text(root, &entry.id, Some("Hello\nCropmark\tSearch")).unwrap();
        assert!(next_unindexed_entry(root).is_none());
        let (views, _) = list_views(root);
        assert_eq!(views[0].ocr_text.as_deref(), Some("Hello Cropmark Search"));
        assert!(views[0].ocr_indexed);

        // 软删除 + 撤销窗口内恢复（含元数据），且撤销只能生效一次
        delete_entry(root, &entry.id).unwrap();
        assert!(read_entry(root, &entry.id).is_err());
        assert!(root.join(PENDING_FILE).is_file());
        assert!(undo_pending_delete(root).unwrap());
        let restored = load_index(root).0.into_iter().find(|e| e.id == entry.id).unwrap();
        assert!(restored.favorite && restored.note == "important" && restored.mode.as_deref() == Some("long"));
        assert!(!undo_pending_delete(root).unwrap());

        // 过期撤销窗口终结删除
        delete_entry(root, &entry.id).unwrap();
        let mut pending = load_pending(root).unwrap();
        pending.deadline = now_millis().saturating_sub(1);
        fs::write(pending_path(root), serde_json::to_string_pretty(&pending).unwrap()).unwrap();
        assert!(!undo_pending_delete(root).unwrap());
        assert!(load_index(root).0.is_empty());
        assert!(!root.join(&entry.file_name).exists());
    }

    #[test]
    fn batch_export_entries_honors_export_1x_and_relative_subdir_template() {
        let dir = tempfile::tempdir().unwrap();
        let out_dir = tempfile::tempdir().unwrap();
        let mut retina = solid(80, 60, [40, 120, 220, 255]);
        retina.scale = 2.0;
        let entry = record_frame(dir.path(), &retina, 20, 100, Some("region"), None).unwrap();

        let export = crate::settings::ExportSettings {
            last_format: crate::settings::ExportFormat::Png,
            export_1x: true,
            use_filename_template: true,
            filename_template: "sub/{mode}_{width}x{height}".into(),
            ..Default::default()
        };
        let count = batch_export_entries(
            dir.path(),
            std::slice::from_ref(&entry.id),
            out_dir.path(),
            &export,
        )
        .expect("batch export 1x");
        assert_eq!(count, 1);
        let exported = out_dir.path().join("sub").join("region_40x30.png");
        assert!(exported.is_file());
        let decoded = decode_png(&fs::read(&exported).unwrap()).unwrap();
        assert_eq!((decoded.width, decoded.height), (40, 30));
    }
}
