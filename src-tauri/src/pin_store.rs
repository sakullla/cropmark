//! R2 贴图持久化(ADR-6):索引与内容存 `app_data_dir/pins/`。
//!
//! - `index.json`:`{ version, pins: [PinRecord] }`,记录几何、旋转/翻转、
//!   透明度与分组;内容为 `<id>.png`(源图,未应用变换,恢复时重建)。
//! - 写入走临时文件 + 替换,避免半成品索引;损坏或更高版本按空索引处理。
//! - 关闭贴图时删除对应 PNG 并重写索引,「已关闭的贴图不因恢复而重现」;
//!   索引是恢复的唯一依据,孤立 PNG 不参与恢复。
//! - 删除与防抖落盘共用 [`io_lock`]:落盘前在锁内重新快照内存状态,
//!   避免「关闭」与后台写盘交错时把已关闭的贴图写回索引。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::capture::buffer::{decode_png, Frame};
use crate::settings::{PinTextSize, PinTextTheme};

/// 贴图来源类型（R5）：图片 / 文本卡片 / 色块（色块复制还原原色值文本）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PinSourceKind {
    #[default]
    Image,
    Text,
    Color,
}

pub const PIN_DIR_NAME: &str = "pins";
pub const INDEX_FILE_NAME: &str = "index.json";
pub const INDEX_VERSION: u32 = 1;
/// 透明度下限:0 会让贴图完全不可见且难以再选中。
pub use cropmark_core::PIN_MIN_OPACITY as MIN_PIN_OPACITY;

/// 单张贴图的持久化状态;`id` 同时决定内容文件名 `<id>.png`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinRecord {
    pub id: String,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
    #[serde(default = "default_scale")]
    pub scale: f64,
    #[serde(default)]
    pub rotation: u32,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixel_grid: Option<bool>,
    #[serde(default)]
    pub source_kind: PinSourceKind,
    #[serde(default)]
    pub text_theme: PinTextTheme,
    #[serde(default)]
    pub text_size: PinTextSize,
}

fn default_scale() -> f64 {
    1.0
}

fn default_opacity() -> f32 {
    1.0
}

impl PinRecord {
    pub fn file_name(&self) -> String {
        format!("{}.png", self.id)
    }

    /// 索引自述字段合法化:非法 id/尺寸的记录不可恢复,直接丢弃;
    /// 旋转归一到 90° 整数倍,透明度钳制下限,分组 id 非法时按未分组。
    pub fn sanitized(mut self) -> Option<Self> {
        if !valid_token(&self.id) {
            return None;
        }
        if !(self.width.is_finite() && self.width > 0.0)
            || !(self.height.is_finite() && self.height > 0.0)
        {
            return None;
        }
        if !self.x.is_finite() || !self.y.is_finite() {
            self.x = 0.0;
            self.y = 0.0;
        }
        if !self.scale.is_finite() || self.scale <= 0.0 {
            self.scale = 1.0;
        }
        self.rotation = (self.rotation / 90 * 90) % 360;
        self.opacity = self.opacity.clamp(MIN_PIN_OPACITY, 1.0);
        self.group = self.group.filter(|group| valid_token(group));
        Some(self)
    }
}

/// id / 分组 id 的安全集合:限制为短 ASCII token,文件路径由 id 派生,
/// 不接受路径分隔符或其它可逃出 `pins/` 的字符。
fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PinIndex {
    version: u32,
    pins: Vec<PinRecord>,
}

impl Default for PinIndex {
    fn default() -> Self {
        Self {
            version: INDEX_VERSION,
            pins: Vec::new(),
        }
    }
}

/// 删除与落盘的串行锁:保证「关闭删除」与后台防抖写入不会交错出旧索引。
pub fn io_lock() -> std::sync::MutexGuard<'static, ()> {
    static IO: Mutex<()> = Mutex::new(());
    IO.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 贴图持久化目录:沿用 0.3.48 的 `app_data_dir/pins/`。路径来自进程上下文,
/// 未安装上下文(测试/极早期)时退回临时目录,与旧实现一致。
pub fn dir() -> PathBuf {
    crate::context::get()
        .map(|ctx| ctx.paths.pins_dir())
        .unwrap_or_else(|| std::env::temp_dir().join("cropmark").join(PIN_DIR_NAME))
}

/// 读取索引并逐条合法化;缺文件/损坏/更高版本都按空索引(不恢复)。
pub fn load_from_dir(dir: &Path) -> Vec<PinRecord> {
    let text = match fs::read_to_string(dir.join(INDEX_FILE_NAME)) {
        Ok(text) => text,
        Err(_) => return Vec::new(),
    };
    let index: PinIndex = match serde_json::from_str(&text) {
        Ok(index) => index,
        Err(_) => return Vec::new(),
    };
    if index.version > INDEX_VERSION {
        return Vec::new();
    }
    sanitize_records(index.pins)
}

/// 记录级合法化:丢弃非法记录,id 去重(保留首条)。
pub fn sanitize_records(records: Vec<PinRecord>) -> Vec<PinRecord> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for record in records {
        let Some(record) = record.sanitized() else {
            continue;
        };
        if !seen.insert(record.id.clone()) {
            continue;
        }
        out.push(record);
    }
    out
}

/// 写内容 PNG + 索引;调用方须持有 [`io_lock`]。
pub fn persist_to_dir(
    dir: &Path,
    records: &[PinRecord],
    contents: &[(String, Vec<u8>)],
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    for (id, png) in contents {
        if !valid_token(id) {
            continue;
        }
        write_atomic(&dir.join(format!("{id}.png")), png)?;
    }
    write_index(dir, records)
}

/// 只重写索引(关闭/恢复剔除记录时用);调用方须持有 [`io_lock`]。
pub fn write_index_to_dir(dir: &Path, records: &[PinRecord]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    write_index(dir, records)
}

fn write_index(dir: &Path, records: &[PinRecord]) -> Result<(), String> {
    let index = PinIndex {
        version: INDEX_VERSION,
        pins: records.to_vec(),
    };
    let text = serde_json::to_string_pretty(&index).map_err(|error| error.to_string())?;
    write_atomic(&dir.join(INDEX_FILE_NAME), text.as_bytes())?;
    prune_orphans(dir, records);
    Ok(())
}

/// 清理索引中已不存在的 `<id>.png`(关闭、内容损坏被剔除、空索引覆盖等),
/// 保证孤立内容不会在后续恢复时被误当作可用记录。
fn prune_orphans(dir: &Path, records: &[PinRecord]) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let keep: BTreeSet<String> = records.iter().map(PinRecord::file_name).collect();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.ends_with(".png") && !keep.contains(name) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 删除单张内容 PNG;索引由调用方按内存状态重写。
pub fn remove_files(dir: &Path, id: &str) {
    if !valid_token(id) {
        return;
    }
    let _ = fs::remove_file(dir.join(format!("{id}.png")));
}

/// 读取并解码某条记录的内容;文件缺失或损坏返回 None(恢复时跳过并剔除)。
pub fn read_frame_from_dir(dir: &Path, record: &PinRecord) -> Option<Frame> {
    let bytes = fs::read(dir.join(record.file_name())).ok()?;
    let mut frame = decode_png(&bytes).ok()?;
    frame.scale = record.scale;
    Some(frame)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temp = path.with_file_name(format!(
        "{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("pin")
    ));
    fs::write(&temp, bytes).map_err(|error| error.to_string())?;
    if fs::rename(&temp, path).is_ok() {
        return Ok(());
    }
    // Windows 上目标已存在时 rename 会失败:先移除旧文件再替换。
    let _ = fs::remove_file(path);
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str) -> PinRecord {
        PinRecord {
            id: id.into(),
            x: 120.5,
            y: 80.0,
            width: 320.0,
            height: 180.0,
            rotation: 90,
            flip_h: false,
            flip_v: true,
            opacity: 0.75,
            scale: 2.0,
            group: Some("g1".into()),
            locked: false,
            pixel_grid: None,
            source_kind: PinSourceKind::Image,
            text_theme: PinTextTheme::Light,
            text_size: PinTextSize::Normal,
        }
    }

    #[test]
    fn pin_store_persistence_sanitize_prune_and_corruption_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        assert!(load_from_dir(root).is_empty());
        fs::write(root.join(INDEX_FILE_NAME), "{not json").unwrap();
        assert!(load_from_dir(root).is_empty());
        fs::write(root.join(INDEX_FILE_NAME), r#"{"version":99,"pins":[{"id":"p1","width":10,"height":10}]}"#).unwrap();
        assert!(load_from_dir(root).is_empty());

        let frame = Frame { width: 4, height: 2, rgba: vec![128; 4 * 2 * 4], scale: 2.0 };
        let png = crate::capture::buffer::encode_png(&frame).unwrap();
        fs::write(root.join("orphan.png"), b"stale").unwrap();
        let records = vec![record("p123-1")];
        persist_to_dir(root, &records, &[("p123-1".into(), png)]).unwrap();
        assert!(!root.join("orphan.png").exists(), "orphan files must be pruned");

        let loaded = load_from_dir(root);
        assert_eq!(loaded, records);
        let decoded = read_frame_from_dir(root, &loaded[0]).unwrap();
        assert_eq!((decoded.width, decoded.height, decoded.scale), (4, 2, 2.0));

        // 清洗非法 id/重复 id/零尺寸/旋转角度与不透明度下限
        let dirty = vec![
            record("ok-1"),
            record("ok-1"),
            record("../escape"),
            PinRecord { width: 0.0, ..record("zero") },
            PinRecord { id: "g".into(), group: Some("bad group".into()), rotation: 450, opacity: 0.0, ..record("g") },
        ];
        let clean = sanitize_records(dirty);
        assert_eq!(clean.len(), 2);
        assert_eq!(clean[1].group, None);
        assert_eq!(clean[1].rotation, 90);
        assert_eq!(clean[1].opacity, MIN_PIN_OPACITY);

        remove_files(root, "p123-1");
        assert!(!root.join("p123-1.png").exists());
        let untouched = root.join("outside.png");
        fs::write(&untouched, b"keep").unwrap();
        remove_files(root, "../outside");
        assert!(untouched.exists());
    }
}
