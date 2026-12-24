//! 标注工具单一注册表（R4/R5）。
//!
//! 从 `src/annotation/index.ts` 的 `TOOL_REGISTRY` 迁移：工具 id、创建方式、
//! 单键快捷键、主/次工具、i18n 词条与等效模式都由这一张表决定。原生预览与
//! 后续覆盖层工作区共用同一语义，避免两套工具条各自维护快捷键。

use crate::i18n;

/// 可作为创建入口的标注工具，与 TS `AnnotationTool` 一一对应，并扩展 R3 选择/吸管/像素标尺工具。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolId {
    Select,
    Arrow,
    Rect,
    Ellipse,
    Highlighter,
    Mosaic,
    Text,
    Number,
    Spotlight,
    Magnifier,
    Bubble,
    Sticker,
    Erase,
    Eyedropper,
    Ruler,
}

/// 合并工具的等效模式：箭头→直线、荧光笔→画笔、马赛克→高斯模糊。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolMode {
    Arrow,
    Line,
    Highlighter,
    Pen,
    Mosaic,
    Blur,
}

impl ToolMode {
    pub fn label(self) -> String {
        i18n::t(match self {
            Self::Arrow => "preview.tool.arrow",
            Self::Line => "preview.tool.line",
            Self::Highlighter => "preview.tool.highlighter",
            Self::Pen => "preview.tool.pen",
            Self::Mosaic => "preview.tool.mosaic",
            Self::Blur => "preview.tool.blur",
        })
    }

    /// 合并工具的保留在 `Annotation` 枚举里的变体（直线/画笔/模糊仍是图元）。
    pub fn id(self) -> &'static str {
        match self {
            Self::Arrow => "arrow",
            Self::Line => "line",
            Self::Highlighter => "highlighter",
            Self::Pen => "pen",
            Self::Mosaic => "mosaic",
            Self::Blur => "blur",
        }
    }
}

/// 创建方式决定画布交互：选择移动、拖拽成一个图元、自由手绘、点击放文字/序号/贴纸、吸管取色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Select,
    Drag,
    Freehand,
    Text,
    Number,
    Sticker,
    Eyedropper,
}

pub struct ModeDefinition {
    pub mode: ToolMode,
}

pub struct ToolDefinition {
    pub id: ToolId,
    /// 常驻工具条；否则收进「更多」。
    pub primary: bool,
    pub kind: ToolKind,
    /// 单键快捷键（小写）。
    pub shortcut: char,
    pub title_key: &'static str,
    pub label_key: &'static str,
    pub hint_key: &'static str,
    pub modes: &'static [ModeDefinition],
    pub default_mode: Option<ToolMode>,
    /// 模式下覆盖的模式专属提示（直线/画笔/模糊）。
    pub mode_hints: &'static [(ToolMode, &'static str)],
}

impl ToolId {
    pub const ALL: [Self; 15] = [
        Self::Select,
        Self::Arrow,
        Self::Rect,
        Self::Ellipse,
        Self::Highlighter,
        Self::Mosaic,
        Self::Text,
        Self::Number,
        Self::Spotlight,
        Self::Magnifier,
        Self::Bubble,
        Self::Sticker,
        Self::Erase,
        Self::Eyedropper,
        Self::Ruler,
    ];

    pub fn definition(self) -> Option<&'static ToolDefinition> {
        REGISTRY.iter().find(|definition| definition.id == self)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Arrow => "arrow",
            Self::Rect => "rect",
            Self::Ellipse => "ellipse",
            Self::Highlighter => "highlighter",
            Self::Mosaic => "mosaic",
            Self::Text => "text",
            Self::Number => "number",
            Self::Spotlight => "spotlight",
            Self::Magnifier => "magnifier",
            Self::Bubble => "bubble",
            Self::Sticker => "sticker",
            Self::Erase => "erase",
            Self::Eyedropper => "eyedropper",
            Self::Ruler => "ruler",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.id() == id)
    }

    pub fn label(self) -> String {
        i18n::t(
            self.definition()
                .map(|definition| definition.label_key)
                .unwrap_or("preview.tool.arrow"),
        )
    }

    pub fn title(self) -> String {
        i18n::t(
            self.definition()
                .map(|definition| definition.title_key)
                .unwrap_or("preview.tool.arrow_title"),
        )
    }

    pub fn hint(self) -> String {
        i18n::t(
            self.definition()
                .map(|definition| definition.hint_key)
                .unwrap_or("preview.note.selection_hint"),
        )
    }

    pub fn hint_key(self) -> Option<&'static str> {
        self.definition().map(|definition| definition.hint_key)
    }

    pub fn kind(self) -> ToolKind {
        self.definition()
            .map(|definition| definition.kind)
            .unwrap_or(ToolKind::Drag)
    }

    pub fn shortcut(self) -> char {
        self.definition()
            .map(|definition| definition.shortcut)
            .unwrap_or(' ')
    }

    pub fn primary(self) -> bool {
        self.definition()
            .is_some_and(|definition| definition.primary)
    }

    /// 合并工具的可用模式；单一工具返回空切片。
    pub fn modes(self) -> &'static [ModeDefinition] {
        self.definition()
            .map(|definition| definition.modes)
            .unwrap_or(&[])
    }

    pub fn default_mode(self) -> Option<ToolMode> {
        self.definition()
            .and_then(|definition| definition.default_mode)
    }

    pub fn mode_hint(self, mode: ToolMode) -> Option<&'static str> {
        self.definition().and_then(|definition| {
            definition
                .mode_hints
                .iter()
                .find(|(candidate, _)| *candidate == mode)
                .map(|(_, key)| *key)
        })
    }

    /// 当前模式下真正要创建的图元 id：直线/画笔/模糊使用保留变体。
    pub fn draft_id(self, mode: ToolMode) -> &'static str {
        match self {
            Self::Arrow if mode == ToolMode::Line => "line",
            Self::Highlighter if mode == ToolMode::Pen => "pen",
            Self::Mosaic if mode == ToolMode::Blur => "blur",
            _ => self.id(),
        }
    }
}

const ARROW_MODES: [ModeDefinition; 2] = [
    ModeDefinition {
        mode: ToolMode::Arrow,
    },
    ModeDefinition {
        mode: ToolMode::Line,
    },
];

const HIGHLIGHTER_MODES: [ModeDefinition; 2] = [
    ModeDefinition {
        mode: ToolMode::Highlighter,
    },
    ModeDefinition {
        mode: ToolMode::Pen,
    },
];

const MOSAIC_MODES: [ModeDefinition; 2] = [
    ModeDefinition {
        mode: ToolMode::Mosaic,
    },
    ModeDefinition {
        mode: ToolMode::Blur,
    },
];

/// 与 TS `TOOL_REGISTRY` 对齐并扩展 R3 工具的完整注册表：顺序即工具条顺序。
pub static REGISTRY: [ToolDefinition; 15] = [
    ToolDefinition {
        id: ToolId::Select,
        primary: true,
        kind: ToolKind::Select,
        shortcut: 'v',
        title_key: "preview.tool.select_title",
        label_key: "preview.tool.select",
        hint_key: "preview.note.select_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Arrow,
        primary: true,
        kind: ToolKind::Drag,
        shortcut: 'a',
        title_key: "preview.tool.arrow_title",
        label_key: "preview.tool.arrow",
        hint_key: "preview.note.arrow_hint",
        modes: &ARROW_MODES,
        default_mode: Some(ToolMode::Arrow),
        mode_hints: &[(ToolMode::Line, "preview.note.line_hint")],
    },
    ToolDefinition {
        id: ToolId::Rect,
        primary: true,
        kind: ToolKind::Drag,
        shortcut: 'r',
        title_key: "preview.tool.rect_title",
        label_key: "preview.tool.rect",
        hint_key: "preview.note.rect_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Ellipse,
        primary: true,
        kind: ToolKind::Drag,
        shortcut: 'e',
        title_key: "preview.tool.ellipse_title",
        label_key: "preview.tool.ellipse",
        hint_key: "preview.note.ellipse_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Highlighter,
        primary: true,
        kind: ToolKind::Freehand,
        shortcut: 'h',
        title_key: "preview.tool.highlighter_title",
        label_key: "preview.tool.highlighter",
        hint_key: "preview.note.highlighter_hint",
        modes: &HIGHLIGHTER_MODES,
        default_mode: Some(ToolMode::Highlighter),
        mode_hints: &[(ToolMode::Pen, "preview.note.pen_hint")],
    },
    ToolDefinition {
        id: ToolId::Mosaic,
        primary: true,
        kind: ToolKind::Drag,
        shortcut: 'm',
        title_key: "preview.tool.mosaic_title",
        label_key: "preview.tool.mosaic",
        hint_key: "preview.note.mosaic_hint",
        modes: &MOSAIC_MODES,
        default_mode: Some(ToolMode::Mosaic),
        mode_hints: &[(ToolMode::Blur, "preview.note.blur_hint")],
    },
    ToolDefinition {
        id: ToolId::Text,
        primary: true,
        kind: ToolKind::Text,
        shortcut: 't',
        title_key: "preview.tool.text_title",
        label_key: "preview.tool.text",
        hint_key: "preview.note.text_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Number,
        primary: false,
        kind: ToolKind::Number,
        shortcut: 'n',
        title_key: "preview.tool.number_title",
        label_key: "preview.tool.number",
        hint_key: "preview.note.number_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Spotlight,
        primary: false,
        kind: ToolKind::Drag,
        shortcut: 's',
        title_key: "preview.tool.spotlight_title",
        label_key: "preview.tool.spotlight",
        hint_key: "preview.note.spotlight_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Magnifier,
        primary: false,
        kind: ToolKind::Drag,
        shortcut: 'g',
        title_key: "preview.tool.magnifier_title",
        label_key: "preview.tool.magnifier",
        hint_key: "preview.note.magnifier_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Bubble,
        primary: false,
        kind: ToolKind::Drag,
        shortcut: 'c',
        title_key: "preview.tool.bubble_title",
        label_key: "preview.tool.bubble",
        hint_key: "preview.note.bubble_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Sticker,
        primary: false,
        kind: ToolKind::Sticker,
        shortcut: 'k',
        title_key: "preview.tool.sticker_title",
        label_key: "preview.tool.sticker",
        hint_key: "preview.note.sticker_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Erase,
        primary: false,
        kind: ToolKind::Drag,
        shortcut: 'x',
        title_key: "preview.tool.erase_title",
        label_key: "preview.tool.erase",
        hint_key: "preview.note.erase_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Eyedropper,
        primary: false,
        kind: ToolKind::Eyedropper,
        shortcut: 'd',
        title_key: "preview.tool.eyedropper_title",
        label_key: "preview.tool.eyedropper",
        hint_key: "preview.note.eyedropper_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
    ToolDefinition {
        id: ToolId::Ruler,
        primary: false,
        kind: ToolKind::Drag,
        shortcut: 'u',
        title_key: "preview.tool.ruler_title",
        label_key: "preview.tool.ruler",
        hint_key: "preview.note.ruler_hint",
        modes: &[],
        default_mode: None,
        mode_hints: &[],
    },
];

/// 与注册表顺序一致的全部工具 id。
pub fn all_tools() -> impl Iterator<Item = ToolId> {
    REGISTRY.iter().map(|definition| definition.id)
}

/// 常驻工具条（对齐 TS `PRIMARY_TOOLS`）。
pub fn primary_tools() -> impl Iterator<Item = ToolId> {
    REGISTRY
        .iter()
        .filter(|definition| definition.primary)
        .map(|definition| definition.id)
}

/// 收进「更多」的工具（对齐 TS `MORE_TOOLS`）。
pub fn more_tools() -> impl Iterator<Item = ToolId> {
    REGISTRY
        .iter()
        .filter(|definition| !definition.primary)
        .map(|definition| definition.id)
}

/// 单键工具快捷键；直线/画笔/模糊返回所属工具与模式。
pub fn tool_for_key(key: char) -> Option<(ToolId, Option<ToolMode>)> {
    let key = key.to_ascii_lowercase();
    if let Some((tool, mode)) = match key {
        'l' => Some((ToolId::Arrow, ToolMode::Line)),
        'p' => Some((ToolId::Highlighter, ToolMode::Pen)),
        'b' => Some((ToolId::Mosaic, ToolMode::Blur)),
        _ => None,
    } {
        return Some((tool, Some(mode)));
    }
    REGISTRY
        .iter()
        .find(|definition| definition.shortcut == key)
        .map(|definition| (definition.id, None))
}

/// 样式预设（颜色/线宽/字号/序号起点），涵盖亮/暗背景常用高对比色（含紫与纯白）。
pub const STYLE_COLORS: [&str; 7] = [
    "#e11d48", "#2563eb", "#f59e0b", "#10b981", "#7c3aed", "#111827", "#ffffff",
];
pub const STYLE_WIDTHS: [f64; 3] = [2.0, 3.0, 5.0];
pub const STYLE_TEXT_SIZES: [f64; 3] = [14.0, 22.0, 32.0];
pub const MIN_NUMBER_START: u32 = 1;
pub const MAX_NUMBER_START: u32 = 999;
pub const DEFAULT_TEXT_SIZE: f64 = 22.0;
/// 贴纸 id 与 i18n 词条；渲染由 `crate::annotate::stickers` 导出时完成。
pub const STICKERS: [&str; 6] = ["star", "heart", "check", "cross", "exclaim", "smile"];

pub fn sticker_label(id: &str) -> String {
    let key = match id {
        "star" => "preview.sticker.star",
        "heart" => "preview.sticker.heart",
        "check" => "preview.sticker.check",
        "cross" => "preview.sticker.cross",
        "exclaim" => "preview.sticker.exclaim",
        "smile" => "preview.sticker.smile",
        _ => "preview.sticker.star",
    };
    i18n::t(key)
}

/// 画布上贴纸的近似字形；导出时由 Rust 贴纸素材替换。
pub fn sticker_glyph(id: &str) -> &'static str {
    match id {
        "heart" => "♥",
        "check" => "✓",
        "cross" => "✕",
        "exclaim" => "!",
        "smile" => "☺",
        _ => "★",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_covers_every_tool_with_unique_shortcuts() {
        let mut shortcuts: Vec<char> = REGISTRY
            .iter()
            .map(|definition| definition.shortcut)
            .collect();
        let count = shortcuts.len();
        shortcuts.sort_unstable();
        shortcuts.dedup();
        assert_eq!(shortcuts.len(), count, "工具快捷键必须唯一");
        for tool in ToolId::ALL {
            assert!(tool.definition().is_some(), "{tool:?} 缺少注册表定义");
            assert_eq!(ToolId::from_id(tool.id()), Some(tool));
            assert!(!tool.label().trim().is_empty());
            assert!(!tool.title().trim().is_empty());
        }
    }

    #[test]
    fn primary_and_more_tools_partition_the_registry() {
        let primary: Vec<ToolId> = primary_tools().collect();
        let more: Vec<ToolId> = more_tools().collect();
        assert_eq!(primary.len() + more.len(), ToolId::ALL.len());
        assert!(primary.contains(&ToolId::Arrow));
        assert!(more.contains(&ToolId::Erase));
    }

    #[test]
    fn merged_tools_expose_modes_and_mode_shortcuts() {
        assert_eq!(
            tool_for_key('l'),
            Some((ToolId::Arrow, Some(ToolMode::Line)))
        );
        assert_eq!(
            tool_for_key('p'),
            Some((ToolId::Highlighter, Some(ToolMode::Pen)))
        );
        assert_eq!(
            tool_for_key('b'),
            Some((ToolId::Mosaic, Some(ToolMode::Blur)))
        );
        assert_eq!(tool_for_key('t'), Some((ToolId::Text, None)));
        assert_eq!(tool_for_key('?'), None);
        assert_eq!(ToolId::Arrow.default_mode(), Some(ToolMode::Arrow));
        assert_eq!(ToolId::Arrow.draft_id(ToolMode::Line), "line");
        assert_eq!(ToolId::Highlighter.draft_id(ToolMode::Pen), "pen");
        assert_eq!(ToolId::Mosaic.draft_id(ToolMode::Blur), "blur");
        assert_eq!(ToolId::Rect.draft_id(ToolMode::Arrow), "rect");
        assert!(ToolId::Mosaic.mode_hint(ToolMode::Blur).is_some());
    }
}
