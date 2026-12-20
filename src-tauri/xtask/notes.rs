//! 发布说明生成：从 git 提交归档为「新特性/修复/其他」。
//!
//! 输出与旧 `.github/scripts/release.mjs` 保持一致：标题、分组、平台说明和
//! macOS 自签名提示都不变，保证已有发布页风格延续。

use std::path::Path;
use std::process::Command;

/// 提交分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Feature,
    Fix,
    Other,
}

impl Group {
    pub fn heading(self) -> &'static str {
        match self {
            Group::Feature => "新特性",
            Group::Fix => "修复",
            Group::Other => "其他",
        }
    }
}

/// 按 Conventional Commit 前缀分类。
pub fn classify(subject: &str) -> Group {
    let prefix = subject.split(':').next().unwrap_or_default();
    let prefix = prefix.split('(').next().unwrap_or_default();
    let prefix = prefix.trim_end_matches('!');
    match prefix {
        "feat" | "perf" => Group::Feature,
        "fix" => Group::Fix,
        _ => Group::Other,
    }
}

/// 提交标题作为纯文本渲染：转义 HTML 与 Markdown 元字符，避免注入。
pub fn escape(subject: &str) -> String {
    let mut html = String::with_capacity(subject.len());
    for character in subject.chars() {
        match character {
            '&' => html.push_str("&amp;"),
            '<' => html.push_str("&lt;"),
            '>' => html.push_str("&gt;"),
            _ => html.push(character),
        }
    }
    let mut escaped = String::with_capacity(html.len());
    for character in html.chars() {
        if "\\`*_{}[]()#+.!|~".contains(character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// 组装发布说明正文。
pub fn format_notes(subjects: &[String], previous: Option<&str>) -> String {
    let groups = [Group::Feature, Group::Fix, Group::Other];
    let mut lines = vec![
        match previous {
            Some(previous) => format!("本版本变更（自 {previous}）："),
            None => "本版本变更（首个发布）：".to_string(),
        },
        String::new(),
    ];
    for group in groups {
        let entries: Vec<String> = subjects
            .iter()
            .filter(|subject| classify(subject) == group)
            .map(|subject| format!("- {}", escape(subject)))
            .collect();
        if entries.is_empty() {
            continue;
        }
        lines.push(format!("### {}", group.heading()));
        lines.push(String::new());
        lines.extend(entries);
        lines.push(String::new());
    }
    lines.extend([
        "---".to_string(),
        String::new(),
        "Windows x64：NSIS EXE；macOS 14+ Apple Silicon：DMG；Linux x64：DEB / AppImage。".to_string(),
        String::new(),
        "macOS 正式包使用固定的自签证书，不提交 Apple 公证。下载后首次打开仍需在系统设置的“隐私与安全性”中允许打开。截图需要屏幕录制权限。".to_string(),
        String::new(),
        "安装包包含离线 OCR 模型，识别过程不联网。".to_string(),
        String::new(),
    ]);
    lines.join("\n")
}

/// 读取 git 历史并生成说明。
pub fn generate(root: &Path, tag: &str, since: Option<&str>) -> Result<String, String> {
    if !tag.starts_with('v') || tag.len() < 2 {
        return Err(format!("发布标签必须形如 v0.1.0，实际是 {tag}"));
    }
    let previous = if let Some(previous) = since {
        let version = previous.strip_prefix('v').ok_or("无效的起始标签")?;
        super::version::validate(version)?;
        previous.to_string()
    } else {
        git(
            root,
            &[
                "describe",
                "--tags",
                "--abbrev=0",
                "--match",
                "v[0-9]*",
                &format!("{tag}^"),
            ],
            true,
        )?
    };
    let previous = previous.trim();
    let range = if previous.is_empty() {
        tag.to_string()
    } else {
        format!("{previous}..{tag}")
    };
    let subjects = git(root, &["log", &range, "--format=%s", "--no-merges"], false)?;
    let subjects: Vec<String> = subjects
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    if subjects.is_empty() {
        return Err(format!("{range} 没有任何提交；确认标签已推送且不是空范围"));
    }
    Ok(format_notes(
        &subjects,
        if previous.is_empty() {
            None
        } else {
            Some(previous)
        },
    ))
}

/// `allow_failure` 为真时返回空串（上一个标签可能不存在）。
fn git(root: &Path, args: &[&str], allow_failure: bool) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .map_err(|error| format!("运行 git 失败: {error}"))?;
    if !output.status.success() {
        if allow_failure {
            return Ok(String::new());
        }
        return Err(format!(
            "git {} 失败（{}）：{}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_conventional_commits() {
        assert_eq!(classify("feat(capture): add window mode"), Group::Feature);
        assert_eq!(classify("perf(ocr): faster"), Group::Feature);
        assert_eq!(classify("fix: crash on exit"), Group::Fix);
        assert_eq!(classify("docs: update readme"), Group::Other);
        assert_eq!(classify("feat!: breaking"), Group::Feature);
        assert_eq!(classify("random subject"), Group::Other);
    }

    #[test]
    fn escapes_markdown_and_html() {
        assert_eq!(
            escape("fix(ui): <b>*bold*_x_</b> & `code`"),
            "fix\\(ui\\): &lt;b&gt;\\*bold\\*\\_x\\_&lt;/b&gt; &amp; \\`code\\`"
        );
    }

    #[test]
    fn formats_groups_and_platform_section() {
        let subjects = vec![
            "feat(ui): native settings".to_string(),
            "fix: tray icon".to_string(),
            "chore: bump".to_string(),
        ];
        let notes = format_notes(&subjects, Some("v0.3.47"));
        assert!(notes.starts_with("本版本变更（自 v0.3.47）：\n\n### 新特性\n\n- feat\\(ui\\): native settings\n\n### 修复\n\n- fix: tray icon\n\n### 其他\n\n- chore: bump\n"));
        assert!(notes.contains("Windows x64：NSIS EXE"));
        assert!(notes.contains("安装包包含离线 OCR 模型"));
    }

    #[test]
    fn rejects_invalid_tags() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert!(generate(dir.path(), "0.3.48", None).is_err());
        assert!(generate(dir.path(), "v", None).is_err());
        assert!(generate(dir.path(), "v0.4.1", Some("v0.4.0..HEAD")).is_err());
    }
}
