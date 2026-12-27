//! 保存文件名模板与不覆盖路径(R11, ADR-12)。

use std::path::{Path, PathBuf};

const MAX_STEM: usize = 120;
const MAX_DIR_SEGMENT: usize = 64;
const MAX_SUBDIR_DEPTH: usize = 8;
const MAX_APP_CHARS: usize = 48;
const MAX_TITLE_CHARS: usize = 64;
const MAX_TEMPLATE: usize = 180;
const MAX_SEQ: u32 = 9999;

/// 模板路径安全校验失败原因（R10）：严格拒绝绝对路径与 `..` 路径穿越。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplatePathError {
    AbsolutePath,
    PathTraversal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameParts {
    pub date: String,
    pub time: String,
    pub datetime: String,
    pub mode: String,
    pub app: Option<String>,
    pub title: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl NameParts {
    pub fn from_clock(clock: [u32; 6], mode: &str) -> Self {
        let date = format!("{:04}-{:02}-{:02}", clock[0], clock[1], clock[2]);
        let time = format!("{:02}-{:02}-{:02}", clock[3], clock[4], clock[5]);
        Self {
            datetime: format!("{date}_{time}"),
            date,
            time,
            mode: mode.to_string(),
            app: None,
            title: None,
            width: None,
            height: None,
        }
    }

    pub fn now(mode: &str) -> Self {
        Self::from_clock(local_date_time(), mode)
    }

    pub fn with_source(mut self, app: Option<&str>, title: Option<&str>) -> Self {
        self.app = app.map(str::to_string);
        self.title = title.map(str::to_string);
        self
    }

    pub fn with_dimensions(mut self, width: u32, height: u32) -> Self {
        self.width = Some(width);
        self.height = Some(height);
        self
    }

    pub fn with_frame(self, frame: &crate::buffer::Frame) -> Self {
        self.with_dimensions(frame.width, frame.height)
    }

    pub fn fallback_stem(&self) -> String {
        format!("Cropmark_{}", self.datetime)
    }
}

/// 校验模板路径安全性：允许相对 `/` 子目录，严格拒绝绝对路径前缀（`/`、`\`、盘符）与 `..` 穿越。
pub fn validate_template_path(template: &str) -> Result<(), TemplatePathError> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(TemplatePathError::AbsolutePath);
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(TemplatePathError::AbsolutePath);
    }
    for segment in trimmed.split(['/', '\\']) {
        if segment.trim() == ".." {
            return Err(TemplatePathError::PathTraversal);
        }
    }
    Ok(())
}

/// 将 `suggest_with` 产生的相对路径安全拼接到目标目录下，拒绝任何非普通组件。
pub fn safe_join_relative(base: &Path, relative: &str) -> Option<PathBuf> {
    if validate_template_path(relative).is_err() {
        return None;
    }
    let mut out = base.to_path_buf();
    let mut count = 0usize;
    for part in relative.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains('\\') || part.contains(':') {
            return None;
        }
        out.push(part);
        count += 1;
    }
    (count > 0).then_some(out)
}

pub fn local_stamp() -> String {
    NameParts::now("region").datetime
}

pub fn sanitize_template(value: &str) -> String {
    let mut out = String::new();
    for ch in value.trim().chars() {
        if ch.is_control() {
            continue;
        }
        out.push(ch);
        if out.chars().count() >= MAX_TEMPLATE {
            break;
        }
    }
    out
}

pub fn suggest_with(
    directory: Option<&Path>,
    template_on: bool,
    template: &str,
    parts: &NameParts,
    extension: &str,
) -> String {
    let extension = extension.trim_matches('.');
    let fallback = parts.fallback_stem();
    if !template_on {
        return unique_file_name(directory, &fallback, extension);
    }
    let template = sanitize_template(template);
    if template.is_empty() || validate_template_path(&template).is_err() {
        return unique_file_name(directory, &fallback, extension);
    }
    let segments: Vec<&str> = template.split('/').collect();
    let (raw_dirs, raw_file) = match segments.split_last() {
        Some((file, dirs)) => (dirs, *file),
        None => (&[][..], template.as_str()),
    };

    let mut dir_segments: Vec<String> = Vec::new();
    for raw_dir in raw_dirs {
        if dir_segments.len() >= MAX_SUBDIR_DEPTH {
            break;
        }
        let expanded = substitute(raw_dir, parts, false);
        let cleaned = sanitize_dir_segment(&expanded);
        if !unusable(&cleaned) && cleaned != "." && cleaned != ".." {
            dir_segments.push(cleaned);
        }
    }

    let sub_dir_buf: Option<PathBuf> = directory.map(|base| {
        let mut path = base.to_path_buf();
        for seg in &dir_segments {
            path.push(seg);
        }
        path
    });
    let target_dir = sub_dir_buf.as_deref();

    let file_name = if raw_file.contains("{seq}") {
        let pattern = sanitize_stem_keep_seq(&substitute(raw_file, parts, true));
        if pattern.contains("{seq}") {
            seq_file_name(target_dir, &pattern, extension, &fallback)
        } else {
            unique_file_name(target_dir, &fallback, extension)
        }
    } else {
        let stem = sanitize_stem(&substitute(raw_file, parts, false));
        let stem = if unusable(&stem) { fallback } else { stem };
        unique_file_name(target_dir, &stem, extension)
    };

    if dir_segments.is_empty() {
        file_name
    } else {
        format!("{}/{}", dir_segments.join("/"), file_name)
    }
}

/// 目标已存在时改为 `stem (n).ext`,保证不覆盖。目录不存在时原样返回。
pub fn unique_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("Cropmark");
    parent.join(unique_file_name(Some(parent), stem, extension))
}

fn seq_file_name(
    directory: Option<&Path>,
    pattern: &str,
    extension: &str,
    fallback: &str,
) -> String {
    for seq in 1..=MAX_SEQ {
        let stem = sanitize_stem(&pattern.replace("{seq}", &seq.to_string()));
        let stem = if unusable(&stem) {
            format!("{fallback}_{seq}")
        } else {
            stem
        };
        let name = join_name(&stem, extension);
        if !name_exists(directory, &name) {
            return name;
        }
    }
    join_name(&format!("{fallback}_{MAX_SEQ}"), extension)
}

fn unique_file_name(directory: Option<&Path>, stem: &str, extension: &str) -> String {
    let stem = sanitize_stem(stem);
    let stem = if unusable(&stem) {
        "Cropmark".to_string()
    } else {
        stem
    };
    let direct = join_name(&stem, extension);
    if !name_exists(directory, &direct) {
        return direct;
    }
    for seq in 1..=MAX_SEQ {
        let name = join_name(&format!("{stem} ({seq})"), extension);
        if !name_exists(directory, &name) {
            return name;
        }
    }
    join_name(&format!("{stem} ({MAX_SEQ})"), extension)
}

fn name_exists(directory: Option<&Path>, name: &str) -> bool {
    directory.is_some_and(|dir| dir.join(name).exists())
}

fn join_name(stem: &str, extension: &str) -> String {
    if extension.is_empty() {
        stem.to_string()
    } else {
        format!("{stem}.{extension}")
    }
}

fn substitute(template: &str, parts: &NameParts, allow_seq: bool) -> String {
    let app_value = sanitize_inline_value(parts.app.as_deref(), MAX_APP_CHARS, "Cropmark");
    let title_value = sanitize_inline_value(parts.title.as_deref(), MAX_TITLE_CHARS, "untitled");
    let width_value = parts.width.unwrap_or(0).to_string();
    let height_value = parts.height.unwrap_or(0).to_string();

    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '{' {
            if let Some(end) = chars[index + 1..].iter().position(|ch| *ch == '}') {
                let key: String = chars[index + 1..index + 1 + end].iter().collect();
                let replacement: Option<&str> = match key.as_str() {
                    "date" => Some(parts.date.as_str()),
                    "time" => Some(parts.time.as_str()),
                    "datetime" => Some(parts.datetime.as_str()),
                    "mode" => Some(parts.mode.as_str()),
                    "app" => Some(app_value.as_str()),
                    "title" => Some(title_value.as_str()),
                    "width" => Some(width_value.as_str()),
                    "height" => Some(height_value.as_str()),
                    "seq" if allow_seq => Some("{seq}"),
                    _ => None,
                };
                if let Some(value) = replacement {
                    out.push_str(value);
                    index += end + 2;
                    continue;
                }
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn sanitize_inline_value(raw: Option<&str>, max_chars: usize, fallback: &str) -> String {
    let Some(raw) = raw else {
        return fallback.to_string();
    };
    let cleaned = sanitize_piece(raw);
    let limited: String = cleaned.chars().take(max_chars).collect();
    let trimmed = limited.trim_matches(|ch: char| ch == ' ' || ch == '.');
    if unusable(trimmed) {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn sanitize_dir_segment(raw: &str) -> String {
    let piece = sanitize_piece(raw);
    let limited: String = piece.chars().take(MAX_DIR_SEGMENT).collect();
    let trimmed = limited.trim_matches(|ch: char| ch == ' ' || ch == '.');
    if is_reserved(trimmed) {
        format!("{trimmed}_")
    } else {
        trimmed.to_string()
    }
}

fn sanitize_stem_keep_seq(raw: &str) -> String {
    raw.split("{seq}")
        .map(sanitize_piece)
        .collect::<Vec<_>>()
        .join("{seq}")
}

fn sanitize_stem(raw: &str) -> String {
    let stem = sanitize_piece(raw);
    if is_reserved(&stem) {
        limit_stem(&format!("{stem}_"))
    } else {
        stem
    }
}

fn sanitize_piece(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    limit_stem(out.trim_matches(|ch: char| ch == ' ' || ch == '.'))
}

fn limit_stem(stem: &str) -> String {
    stem.chars().take(MAX_STEM).collect()
}

fn unusable(stem: &str) -> bool {
    let trimmed = stem.trim();
    trimmed.is_empty()
        || trimmed
            .chars()
            .all(|ch| ch == '_' || ch == '.' || ch == ' ')
}

fn is_reserved(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem);
    matches!(
        base.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

#[cfg(windows)]
fn local_date_time() -> [u32; 6] {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let now = unsafe { GetLocalTime() };
    [
        u32::from(now.wYear),
        u32::from(now.wMonth),
        u32::from(now.wDay),
        u32::from(now.wHour),
        u32::from(now.wMinute),
        u32::from(now.wSecond),
    ]
}

#[cfg(not(windows))]
fn local_date_time() -> [u32; 6] {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut broken = std::mem::zeroed();
        libc::localtime_r(&now, &mut broken);
        [
            (broken.tm_year + 1900) as u32,
            (broken.tm_mon + 1) as u32,
            broken.tm_mday as u32,
            broken.tm_hour as u32,
            broken.tm_min as u32,
            broken.tm_sec as u32,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_template_placeholders_sanitization_and_uniqueness() {
        let parts = NameParts::from_clock([2026, 4, 15, 9, 8, 7], "region");
        assert_eq!(
            suggest_with(None, false, "{mode}", &parts, "png"),
            "Cropmark_2026-04-15_09-08-07.png"
        );
        assert_eq!(
            suggest_with(None, true, "Shot_{date}_{time}_{mode}_{unknown}", &parts, "png"),
            "Shot_2026-04-15_09-08-07_region_{unknown}.png"
        );
        assert_eq!(suggest_with(None, true, "CON", &parts, "png"), "CON_.png");
        assert_eq!(
            suggest_with(None, true, "a/b:c*d?e", &parts, "webp"),
            "a/b_c_d_e.webp"
        );
        assert_eq!(
            suggest_with(None, true, "///...", &parts, "png"),
            "Cropmark_2026-04-15_09-08-07.png"
        );

        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("shot_1.png"), b"x").unwrap();
        assert_eq!(
            suggest_with(Some(dir.path()), true, "shot_{seq}", &parts, "png"),
            "shot_2.png"
        );

        let existing = dir.path().join("demo.png");
        std::fs::write(&existing, b"x").unwrap();
        assert_eq!(unique_path(&existing), dir.path().join("demo (1).png"));
    }

    #[test]
    fn filename_template_extended_variables_subdirs_and_path_safety() {
        let parts = NameParts::from_clock([2026, 4, 15, 9, 8, 7], "window")
            .with_source(Some("Safari/Beta"), Some("Quarterly: Report*2026"))
            .with_dimensions(1920, 1080);

        let dir = tempfile::tempdir().expect("temp dir");
        let sub = dir.path().join("2026-04-15");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("Safari_Beta_1920x1080_1.png"), b"x").unwrap();

        assert_eq!(
            suggest_with(
                Some(dir.path()),
                true,
                "{date}/{app}_{width}x{height}_{seq}",
                &parts,
                "png"
            ),
            "2026-04-15/Safari_Beta_1920x1080_2.png"
        );
        assert_eq!(
            suggest_with(None, true, "{app}/{title}", &parts, "png"),
            "Safari_Beta/Quarterly_ Report_2026.png"
        );

        // Missing app/title fall back safely
        let bare = NameParts::from_clock([2026, 4, 15, 9, 8, 7], "region");
        assert_eq!(
            suggest_with(None, true, "{app}_{title}_{width}x{height}", &bare, "png"),
            "Cropmark_untitled_0x0.png"
        );

        // Reserved subdirectory segment sanitized
        assert_eq!(
            suggest_with(None, true, "CON/shot", &bare, "png"),
            "CON_/shot.png"
        );

        // Reject absolute paths and path traversal
        assert_eq!(
            validate_template_path("/etc/passwd"),
            Err(TemplatePathError::AbsolutePath)
        );
        assert_eq!(
            validate_template_path("\\Windows\\shot"),
            Err(TemplatePathError::AbsolutePath)
        );
        assert_eq!(
            validate_template_path("C:/Users/shot"),
            Err(TemplatePathError::AbsolutePath)
        );
        assert_eq!(
            validate_template_path("../escape"),
            Err(TemplatePathError::PathTraversal)
        );
        assert_eq!(
            validate_template_path("sub/../escape"),
            Err(TemplatePathError::PathTraversal)
        );
        assert_eq!(
            validate_template_path("sub\\..\\escape"),
            Err(TemplatePathError::PathTraversal)
        );

        let fallback = "Cropmark_2026-04-15_09-08-07.png";
        for bad in ["/etc/shot", "C:/shot", "../shot", "a/../b", ".."] {
            assert_eq!(suggest_with(None, true, bad, &bare, "png"), fallback);
        }

        // safe_join_relative
        assert_eq!(
            safe_join_relative(dir.path(), "2026-04-15/shot.png"),
            Some(dir.path().join("2026-04-15").join("shot.png"))
        );
        assert_eq!(safe_join_relative(dir.path(), "../shot.png"), None);
        assert_eq!(safe_join_relative(dir.path(), "/abs/shot.png"), None);
    }
}
