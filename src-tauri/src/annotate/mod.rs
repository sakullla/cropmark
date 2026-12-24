pub(crate) mod blur;
mod mosaic;
pub(crate) mod raster;
pub(crate) mod stickers;

pub(crate) use raster::parse_hex_color;
pub use raster::rasterize;
pub use raster::rasterize_lenient;

use serde::{Deserialize, Serialize};

/// 默认标注色（玫红），与 v0.1.3 前的 STROKE 像素值一致。
pub const DEFAULT_COLOR: &str = "#e11d48";

/// 荧光笔固定半透明阿尔法（0–1），与前端 paintPolyline 的荧光笔分支一致；
/// 用户选择的颜色只决定色相，透明度由工具语义固定。
pub const HIGHLIGHTER_ALPHA: f32 = 0.38;

/// 高斯模糊 sigma 允许范围（物理像素）；默认 sigma 由前端按区域自适应。
pub const MIN_BLUR_SIGMA: f64 = 0.5;
pub const MAX_BLUR_SIGMA: f64 = 128.0;

/// 遮盖类工具（马赛克/高斯模糊）区域最小边长（物理像素）：
/// 更小的选区不产生可见遮盖效果，直接视为无效标注。与马赛克既有
/// `is_exportable` 的 1.0 相比，模糊需要至少 2px 才能改变像素。
pub const MIN_MASK_EDGE: f64 = 2.0;

/// R5:放大镜默认倍率与允许范围（倍率上限用于避免超大缩放采样）。
pub const DEFAULT_MAGNIFIER_ZOOM: f64 = 3.0;
pub const MIN_MAGNIFIER_ZOOM: f64 = 1.2;
pub const MAX_MAGNIFIER_ZOOM: f64 = 8.0;

/// R5:聚光灯默认暗度（0–1，越大圈外越暗）。
pub const DEFAULT_SPOTLIGHT_DIM: f64 = 0.55;

/// R5:擦除周边取样的采样环带宽（物理像素）。
pub const ERASE_SAMPLE_RING: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Annotation {
    Arrow {
        from: Point,
        to: Point,
        #[serde(default = "default_color")]
        color: String,
        /// 线宽档位（逻辑像素）；None = 沿用既有 3×scale 推导。
        #[serde(default)]
        stroke_width: Option<f64>,
        /// 双向箭头开关（起点与终点均绘制箭头）。
        #[serde(default)]
        bidirectional: bool,
        /// 二次贝塞尔曲线相对中点的控制点偏移（帧物理像素）；None 表示直线箭头。
        #[serde(default)]
        curve_offset: Option<(f64, f64)>,
    },
    Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_color")]
        color: String,
        #[serde(default)]
        stroke_width: Option<f64>,
        #[serde(default)]
        filled: bool,
        #[serde(default)]
        dashed: bool,
    },
    Mosaic {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_block")]
        block: u32,
    },
    Text {
        x: f64,
        y: f64,
        text: String,
        #[serde(default = "default_text_size")]
        size: f64,
        #[serde(default = "default_color")]
        color: String,
        #[serde(default)]
        background: bool,
    },
    Ellipse {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_color")]
        color: String,
        #[serde(default)]
        stroke_width: Option<f64>,
        #[serde(default)]
        filled: bool,
        #[serde(default)]
        dashed: bool,
    },
    Line {
        from: Point,
        to: Point,
        #[serde(default = "default_color")]
        color: String,
        #[serde(default)]
        stroke_width: Option<f64>,
        #[serde(default)]
        dashed: bool,
    },
    Number {
        x: f64,
        y: f64,
        value: u32,
        #[serde(default = "default_text_size")]
        size: f64,
        #[serde(default = "default_color")]
        color: String,
    },
    Highlighter {
        points: Vec<Point>,
        #[serde(default = "default_color")]
        color: String,
        #[serde(default)]
        stroke_width: Option<f64>,
    },
    Pen {
        points: Vec<Point>,
        #[serde(default = "default_color")]
        color: String,
        #[serde(default)]
        stroke_width: Option<f64>,
    },
    Blur {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_sigma")]
        sigma: f64,
    },
    /// R5:聚光灯。区域保持原样，其余按 `dim` 变暗。
    Spotlight {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_dim")]
        dim: f64,
    },
    /// R5:放大镜。区域中心按 `zoom` 倍率就地放大并加边框。
    Magnifier {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_zoom")]
        zoom: f64,
        #[serde(default = "default_color")]
        color: String,
    },
    /// R5:对话气泡。圆角矩形 + 可调指向尾，文本按框宽自动换行。
    Bubble {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default)]
        text: String,
        #[serde(default = "default_text_size")]
        size: f64,
        #[serde(default = "default_color")]
        color: String,
        /// 自定义尾尖锚点（帧物理像素绝对坐标）；None 使用默认左下尾尖。
        #[serde(default)]
        tail: Option<(f64, f64)>,
    },
    /// R5:贴纸。`sticker` 为随包素材 id（`annotate::stickers`）。
    Sticker {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        sticker: String,
    },
    /// R5:内容擦除。`color` 为 None 时用区域周边像素均值填充。
    Erase {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default)]
        color: Option<String>,
    },
    /// R3:像素标尺标注，记录起止两点并在画面与导出中渲染测距标尺线及物理/逻辑像素读数。
    Ruler {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        #[serde(default = "default_color")]
        color: String,
        #[serde(default = "default_ruler_scale")]
        scale_factor: f64,
    },
}

fn default_ruler_scale() -> f64 {
    1.0
}

fn default_block() -> u32 {
    12
}

fn default_text_size() -> f64 {
    22.0
}

fn default_sigma() -> f64 {
    12.0
}

fn default_dim() -> f64 {
    DEFAULT_SPOTLIGHT_DIM
}

fn default_zoom() -> f64 {
    DEFAULT_MAGNIFIER_ZOOM
}

fn default_color() -> String {
    DEFAULT_COLOR.into()
}

/// 折线总长度；用于过滤单点/零位移的自由绘制图元。
fn polyline_length(points: &[Point]) -> f64 {
    points
        .windows(2)
        .map(|pair| (pair[1].x - pair[0].x).hypot(pair[1].y - pair[0].y))
        .sum()
}

impl Annotation {
    pub fn is_exportable(&self) -> bool {
        match self {
            Self::Text { text, .. } => !text.trim().is_empty(),
            Self::Arrow { from, to, .. } | Self::Line { from, to, .. } => {
                (from.x - to.x).abs() >= 1.0 || (from.y - to.y).abs() >= 1.0
            }
            Self::Rect { width, height, .. }
            | Self::Mosaic { width, height, .. }
            | Self::Ellipse { width, height, .. } => width.abs() >= 1.0 && height.abs() >= 1.0,
            Self::Number { value, .. } => *value > 0,
            Self::Highlighter { points, .. } | Self::Pen { points, .. } => {
                points.len() >= 2 && polyline_length(points) >= 1.0
            }
            Self::Blur {
                width,
                height,
                sigma,
                ..
            } => {
                width.abs() >= MIN_MASK_EDGE
                    && height.abs() >= MIN_MASK_EDGE
                    && sigma.is_finite()
                    && *sigma > 0.0
            }
            Self::Spotlight {
                width, height, dim, ..
            } => {
                width.abs() >= MIN_MASK_EDGE
                    && height.abs() >= MIN_MASK_EDGE
                    && dim.is_finite()
                    && *dim > 0.0
            }
            Self::Magnifier {
                width,
                height,
                zoom,
                ..
            } => {
                width.abs() >= MIN_MASK_EDGE
                    && height.abs() >= MIN_MASK_EDGE
                    && zoom.is_finite()
                    && *zoom > 1.0
            }
            Self::Bubble { width, height, .. } | Self::Erase { width, height, .. } => {
                width.abs() >= MIN_MASK_EDGE && height.abs() >= MIN_MASK_EDGE
            }
            Self::Sticker {
                width,
                height,
                sticker,
                ..
            } => {
                width.abs() >= MIN_MASK_EDGE
                    && height.abs() >= MIN_MASK_EDGE
                    && !sticker.trim().is_empty()
            }
            Self::Ruler { x1, y1, x2, y2, .. } => {
                (x1 - x2).abs() >= 1.0 || (y1 - y2).abs() >= 1.0
            }
        }
    }
}

pub fn exportable(ops: &[Annotation]) -> Vec<Annotation> {
    ops.iter()
        .filter(|op| op.is_exportable())
        .cloned()
        .collect()
}

/// 平移单个图元(dx/dy 加到全部坐标);选区即时标注把整屏坐标映射到
/// 裁剪坐标系时与 `translated_all` 共用。
pub fn translated(op: &Annotation, dx: f64, dy: f64) -> Annotation {
    let point = |point: &Point| Point {
        x: point.x + dx,
        y: point.y + dy,
    };
    let points = |points: &[Point]| points.iter().map(point).collect::<Vec<_>>();
    match op {
        Annotation::Arrow {
            from,
            to,
            color,
            stroke_width,
            bidirectional,
            curve_offset,
        } => Annotation::Arrow {
            from: point(from),
            to: point(to),
            color: color.clone(),
            stroke_width: *stroke_width,
            bidirectional: *bidirectional,
            curve_offset: *curve_offset,
        },
        Annotation::Rect {
            x,
            y,
            width,
            height,
            color,
            stroke_width,
            filled,
            dashed,
        } => Annotation::Rect {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            color: color.clone(),
            stroke_width: *stroke_width,
            filled: *filled,
            dashed: *dashed,
        },
        Annotation::Mosaic {
            x,
            y,
            width,
            height,
            block,
        } => Annotation::Mosaic {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            block: *block,
        },
        Annotation::Text {
            x,
            y,
            text,
            size,
            color,
            background,
        } => Annotation::Text {
            x: x + dx,
            y: y + dy,
            text: text.clone(),
            size: *size,
            color: color.clone(),
            background: *background,
        },
        Annotation::Ellipse {
            x,
            y,
            width,
            height,
            color,
            stroke_width,
            filled,
            dashed,
        } => Annotation::Ellipse {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            color: color.clone(),
            stroke_width: *stroke_width,
            filled: *filled,
            dashed: *dashed,
        },
        Annotation::Line {
            from,
            to,
            color,
            stroke_width,
            dashed,
        } => Annotation::Line {
            from: point(from),
            to: point(to),
            color: color.clone(),
            stroke_width: *stroke_width,
            dashed: *dashed,
        },
        Annotation::Number {
            x,
            y,
            value,
            size,
            color,
        } => Annotation::Number {
            x: x + dx,
            y: y + dy,
            value: *value,
            size: *size,
            color: color.clone(),
        },
        Annotation::Highlighter {
            points: polyline,
            color,
            stroke_width,
        } => Annotation::Highlighter {
            points: points(polyline),
            color: color.clone(),
            stroke_width: *stroke_width,
        },
        Annotation::Pen {
            points: polyline,
            color,
            stroke_width,
        } => Annotation::Pen {
            points: points(polyline),
            color: color.clone(),
            stroke_width: *stroke_width,
        },
        Annotation::Blur {
            x,
            y,
            width,
            height,
            sigma,
        } => Annotation::Blur {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            sigma: *sigma,
        },
        Annotation::Spotlight {
            x,
            y,
            width,
            height,
            dim,
        } => Annotation::Spotlight {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            dim: *dim,
        },
        Annotation::Magnifier {
            x,
            y,
            width,
            height,
            zoom,
            color,
        } => Annotation::Magnifier {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            zoom: *zoom,
            color: color.clone(),
        },
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            text,
            size,
            color,
            tail,
        } => Annotation::Bubble {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            text: text.clone(),
            size: *size,
            color: color.clone(),
            tail: tail.map(|(tx, ty)| (tx + dx, ty + dy)),
        },
        Annotation::Sticker {
            x,
            y,
            width,
            height,
            sticker,
        } => Annotation::Sticker {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            sticker: sticker.clone(),
        },
        Annotation::Erase {
            x,
            y,
            width,
            height,
            color,
        } => Annotation::Erase {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            color: color.clone(),
        },
        Annotation::Ruler {
            x1,
            y1,
            x2,
            y2,
            color,
            scale_factor,
        } => Annotation::Ruler {
            x1: x1 + dx,
            y1: y1 + dy,
            x2: x2 + dx,
            y2: y2 + dy,
            color: color.clone(),
            scale_factor: *scale_factor,
        },
    }
}

pub fn translated_all(ops: &[Annotation], dx: f64, dy: f64) -> Vec<Annotation> {
    ops.iter().map(|op| translated(op, dx, dy)).collect()
}

/// R6:预览旋转/裁剪的坐标映射,与 `capture::buffer` 的像素变换共用同一几何:
/// 顺时针 (x, y) → (h - y, x),逆时针 (x, y) → (y, w - x),裁剪平移 (-x0, -y0)。
/// 旋转按边界坐标计算,90° 时轴对齐矩形宽高互换;帧尺寸为变换前的值。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameTransform {
    RotateCw { height: f64 },
    RotateCcw { width: f64 },
    Crop { dx: f64, dy: f64 },
}

impl FrameTransform {
    pub fn map_point(self, x: f64, y: f64) -> (f64, f64) {
        match self {
            Self::RotateCw { height } => (height - y, x),
            Self::RotateCcw { width } => (y, width - x),
            Self::Crop { dx, dy } => (x + dx, y + dy),
        }
    }

    /// 轴对齐矩形的重映射:取两角映射后的包围盒(90° 旋转宽高互换)。
    pub fn map_bounds(self, x: f64, y: f64, width: f64, height: f64) -> (f64, f64, f64, f64) {
        let (x0, y0) = self.map_point(x, y);
        let (x1, y1) = self.map_point(x + width, y + height);
        let left = x0.min(x1);
        let top = y0.min(y1);
        (left, top, (x1 - x0).abs(), (y1 - y0).abs())
    }
    /// 向量（相对位移）的旋转映射：用于弯曲箭头 `curve_offset` 跟随旋转/裁剪。
    pub fn map_vector(self, vx: f64, vy: f64) -> (f64, f64) {
        match self {
            Self::RotateCw { .. } => (-vy, vx),
            Self::RotateCcw { .. } => (vy, -vx),
            Self::Crop { .. } => (vx, vy),
        }
    }
}

/// 单个图元的重映射:包围盒类图元按 `map_bounds` 换位,折线/箭头按点映射,
/// 文字与序号等定点图元映射锚点(不引入旋转属性,保持既有坐标 schema)。
pub fn transformed(op: &Annotation, transform: FrameTransform) -> Annotation {
    let point = |point: &Point| {
        let (x, y) = transform.map_point(point.x, point.y);
        Point { x, y }
    };
    let points = |points: &[Point]| points.iter().map(point).collect::<Vec<_>>();
    let bounds =
        |x: f64, y: f64, width: f64, height: f64| transform.map_bounds(x, y, width, height);
    match op {
        Annotation::Arrow {
            from,
            to,
            color,
            stroke_width,
            bidirectional,
            curve_offset,
        } => Annotation::Arrow {
            from: point(from),
            to: point(to),
            color: color.clone(),
            stroke_width: *stroke_width,
            bidirectional: *bidirectional,
            curve_offset: curve_offset.map(|(vx, vy)| transform.map_vector(vx, vy)),
        },
        Annotation::Rect {
            x,
            y,
            width,
            height,
            color,
            stroke_width,
            filled,
            dashed,
        } => {
            let (x, y, width, height) = bounds(*x, *y, *width, *height);
            Annotation::Rect {
                x,
                y,
                width,
                height,
                color: color.clone(),
                stroke_width: *stroke_width,
                filled: *filled,
                dashed: *dashed,
            }
        }
        Annotation::Mosaic {
            x,
            y,
            width,
            height,
            block,
        } => {
            let (x, y, width, height) = bounds(*x, *y, *width, *height);
            Annotation::Mosaic {
                x,
                y,
                width,
                height,
                block: *block,
            }
        }
        Annotation::Text {
            x,
            y,
            text,
            size,
            color,
            background,
        } => {
            let (x, y) = transform.map_point(*x, *y);
            Annotation::Text {
                x,
                y,
                text: text.clone(),
                size: *size,
                color: color.clone(),
                background: *background,
            }
        }
        Annotation::Ellipse {
            x,
            y,
            width,
            height,
            color,
            stroke_width,
            filled,
            dashed,
        } => {
            let (x, y, width, height) = bounds(*x, *y, *width, *height);
            Annotation::Ellipse {
                x,
                y,
                width,
                height,
                color: color.clone(),
                stroke_width: *stroke_width,
                filled: *filled,
                dashed: *dashed,
            }
        }
        Annotation::Line {
            from,
            to,
            color,
            stroke_width,
            dashed,
        } => Annotation::Line {
            from: point(from),
            to: point(to),
            color: color.clone(),
            stroke_width: *stroke_width,
            dashed: *dashed,
        },
        Annotation::Number {
            x,
            y,
            value,
            size,
            color,
        } => {
            let (x, y) = transform.map_point(*x, *y);
            Annotation::Number {
                x,
                y,
                value: *value,
                size: *size,
                color: color.clone(),
            }
        }
        Annotation::Highlighter {
            points: polyline,
            color,
            stroke_width,
        } => Annotation::Highlighter {
            points: points(polyline),
            color: color.clone(),
            stroke_width: *stroke_width,
        },
        Annotation::Pen {
            points: polyline,
            color,
            stroke_width,
        } => Annotation::Pen {
            points: points(polyline),
            color: color.clone(),
            stroke_width: *stroke_width,
        },
        Annotation::Blur {
            x,
            y,
            width,
            height,
            sigma,
        } => {
            let (x, y, width, height) = bounds(*x, *y, *width, *height);
            Annotation::Blur {
                x,
                y,
                width,
                height,
                sigma: *sigma,
            }
        }
        Annotation::Spotlight {
            x,
            y,
            width,
            height,
            dim,
        } => {
            let (x, y, width, height) = bounds(*x, *y, *width, *height);
            Annotation::Spotlight {
                x,
                y,
                width,
                height,
                dim: *dim,
            }
        }
        Annotation::Magnifier {
            x,
            y,
            width,
            height,
            zoom,
            color,
        } => {
            let (x, y, width, height) = bounds(*x, *y, *width, *height);
            Annotation::Magnifier {
                x,
                y,
                width,
                height,
                zoom: *zoom,
                color: color.clone(),
            }
        }
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            text,
            size,
            color,
            tail,
        } => {
            let (x, y, width, height) = bounds(*x, *y, *width, *height);
            Annotation::Bubble {
                x,
                y,
                width,
                height,
                text: text.clone(),
                size: *size,
                color: color.clone(),
                tail: tail.map(|(tx, ty)| transform.map_point(tx, ty)),
            }
        }
        Annotation::Sticker {
            x,
            y,
            width,
            height,
            sticker,
        } => {
            let (x, y, width, height) = bounds(*x, *y, *width, *height);
            Annotation::Sticker {
                x,
                y,
                width,
                height,
                sticker: sticker.clone(),
            }
        }
        Annotation::Erase {
            x,
            y,
            width,
            height,
            color,
        } => {
            let (x, y, width, height) = bounds(*x, *y, *width, *height);
            Annotation::Erase {
                x,
                y,
                width,
                height,
                color: color.clone(),
            }
        }
        Annotation::Ruler {
            x1,
            y1,
            x2,
            y2,
            color,
            scale_factor,
        } => {
            let (nx1, ny1) = transform.map_point(*x1, *y1);
            let (nx2, ny2) = transform.map_point(*x2, *y2);
            Annotation::Ruler {
                x1: nx1,
                y1: ny1,
                x2: nx2,
                y2: ny2,
                color: color.clone(),
                scale_factor: *scale_factor,
            }
        }
    }
}

pub fn transformed_all(ops: &[Annotation], transform: FrameTransform) -> Vec<Annotation> {
    ops.iter().map(|op| transformed(op, transform)).collect()
}

/// 计算文字背景底板的高对比底色：按 WCAG 相对亮度自动在深墨底与亮白底中取对比度更高者，
/// 预览画布与最终光栅导出共用同一底色，保证复杂背景上可读且所见即所得。
pub(crate) fn text_background_color(fg: [u8; 4]) -> [u8; 4] {
    fn channel_linear(c: u8) -> f64 {
        let s = f64::from(c) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    let lum = 0.2126 * channel_linear(fg[0])
        + 0.7152 * channel_linear(fg[1])
        + 0.0722 * channel_linear(fg[2]);
    let contrast_white = (1.0 + 0.05) / (lum + 0.05);
    let dark_lum = 0.0086; // #111827
    let contrast_dark = (lum + 0.05) / (dark_lum + 0.05);
    if contrast_dark > contrast_white {
        [0x11, 0x18, 0x27, 228]
    } else {
        [0xff, 0xff, 0xff, 236]
    }
}

/// 气泡尾尖附着的矩形边，用于绘边时避开尾尖开口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BubbleEdge {
    Bottom,
    Top,
    Left,
    Right,
}

/// 气泡归一化主体与尾尖几何：预览、导出、命中与手柄共用同一计算，确保严格 WYSIWYG。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BubbleGeometry {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    pub edge: BubbleEdge,
    pub base_a: (f64, f64),
    pub base_b: (f64, f64),
    pub apex: (f64, f64),
}

pub(crate) fn bubble_geometry(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    tail: Option<(f64, f64)>,
) -> BubbleGeometry {
    let (nx, nw) = if width < 0.0 {
        (x + width, -width)
    } else {
        (x, width)
    };
    let (ny, nh) = if height < 0.0 {
        (y + height, -height)
    } else {
        (y, height)
    };
    let nw = nw.max(1.0);
    let nh = nh.max(1.0);
    let radius = (nw.min(nh) * 0.22).clamp(4.0, 18.0).min(nw * 0.5).min(nh * 0.5);
    let default_tail = (nh * 0.45).clamp(10.0, 40.0);
    let custom_apex = tail.filter(|(tx, ty)| tx.is_finite() && ty.is_finite());
    let apex = custom_apex.unwrap_or((nx - default_tail * 0.35, ny + nh + default_tail));

    let (edge, base_a, base_b) = if custom_apex.is_none() {
        let min_x = nx + radius;
        let max_x = (nx + nw - radius).max(min_x);
        let a = (nx + nw * 0.14).clamp(min_x, max_x);
        let b = (nx + nw * 0.42).clamp(a, max_x);
        (BubbleEdge::Bottom, (a, ny + nh), (b, ny + nh))
    } else {
        let cx = nx + nw * 0.5;
        let cy = ny + nh * 0.5;
        let dx = (apex.0 - cx) / (nw * 0.5).max(1.0);
        let dy = (apex.1 - cy) / (nh * 0.5).max(1.0);
        if dy.abs() >= dx.abs() {
            let min_x = nx + radius;
            let max_x = (nx + nw - radius).max(min_x);
            let span = (max_x - min_x).max(0.0);
            let half = (nw * 0.14).clamp(5.0, 22.0).min(span * 0.45);
            let center = apex.0.clamp(min_x + half, (max_x - half).max(min_x + half));
            let y_edge = if dy >= 0.0 { ny + nh } else { ny };
            let edge = if dy >= 0.0 {
                BubbleEdge::Bottom
            } else {
                BubbleEdge::Top
            };
            (
                edge,
                ((center - half).clamp(min_x, max_x), y_edge),
                ((center + half).clamp(min_x, max_x), y_edge),
            )
        } else {
            let min_y = ny + radius;
            let max_y = (ny + nh - radius).max(min_y);
            let span = (max_y - min_y).max(0.0);
            let half = (nh * 0.16).clamp(5.0, 20.0).min(span * 0.45);
            let center = apex.1.clamp(min_y + half, (max_y - half).max(min_y + half));
            let x_edge = if dx >= 0.0 { nx + nw } else { nx };
            let edge = if dx >= 0.0 {
                BubbleEdge::Right
            } else {
                BubbleEdge::Left
            };
            (
                edge,
                (x_edge, (center - half).clamp(min_y, max_y)),
                (x_edge, (center + half).clamp(min_y, max_y)),
            )
        }
    };
    BubbleGeometry {
        x: nx,
        y: ny,
        width: nw,
        height: nh,
        radius,
        edge,
        base_a,
        base_b,
        apex,
    }
}

/// 弯曲箭头的二次贝塞尔控制点；若偏移小于 1px 则视为直线返回 `None`。
pub(crate) fn arrow_control_point(
    from: Point,
    to: Point,
    curve_offset: Option<(f64, f64)>,
) -> Option<Point> {
    let (dx, dy) = curve_offset?;
    if !dx.is_finite() || !dy.is_finite() || dx.hypot(dy) < 1.0 {
        return None;
    }
    Some(Point {
        x: (from.x + to.x) * 0.5 + dx,
        y: (from.y + to.y) * 0.5 + dy,
    })
}

/// 弯曲箭头上的中点（供曲线控制手柄显示与拖拽，拖到哪里曲线中点就到哪里）。
pub(crate) fn arrow_curve_midpoint(
    from: Point,
    to: Point,
    curve_offset: Option<(f64, f64)>,
) -> Point {
    let mid_x = (from.x + to.x) * 0.5;
    let mid_y = (from.y + to.y) * 0.5;
    if let Some(ctrl) = arrow_control_point(from, to, curve_offset) {
        Point {
            x: 0.25 * from.x + 0.5 * ctrl.x + 0.25 * to.x,
            y: 0.25 * from.y + 0.5 * ctrl.y + 0.25 * to.y,
        }
    } else {
        Point { x: mid_x, y: mid_y }
    }
}

/// 采样二次贝塞尔箭头路径（含起止点）。
pub(crate) fn sample_arrow_points(
    from: Point,
    to: Point,
    curve_offset: Option<(f64, f64)>,
    steps: usize,
) -> Vec<Point> {
    let Some(ctrl) = arrow_control_point(from, to, curve_offset) else {
        return vec![from, to];
    };
    let steps = steps.max(4);
    let mut out = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let inv = 1.0 - t;
        out.push(Point {
            x: inv * inv * from.x + 2.0 * inv * t * ctrl.x + t * t * to.x,
            y: inv * inv * from.y + 2.0 * inv * t * ctrl.y + t * t * to.y,
        });
    }
    out
}

/// 格式化像素标尺读数：显示物理像素，在 HiDPI (`scale_factor > 1.05`) 下同步显示逻辑像素。
pub(crate) fn format_ruler_label(dx: f64, dy: f64, scale_factor: f64) -> String {
    let dist_px = dx.hypot(dy).round().max(0.0) as u32;
    let scale = if scale_factor.is_finite() && scale_factor > 1.05 {
        Some(scale_factor)
    } else {
        None
    };
    match scale {
        Some(s) => {
            let logical = (dx.hypot(dy) / s).round().max(0.0) as u32;
            format!("{dist_px}px ({logical}pt)")
        }
        None => format!("{dist_px}px"),
    }
}

/// 像素标尺四向边缘对比度自动测距结果（帧物理像素坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContrastEdges {
    pub origin_x: i32,
    pub origin_y: i32,
    pub left_x: i32,
    pub right_x: i32,
    pub top_y: i32,
    pub bottom_y: i32,
}

impl ContrastEdges {
    /// 闭区间 `[left_x, right_x]` 覆盖的水平物理像素数。
    pub fn horizontal_px(self) -> u32 {
        (self.right_x - self.left_x + 1).max(0) as u32
    }

    /// 闭区间 `[top_y, bottom_y]` 覆盖的垂直物理像素数。
    pub fn vertical_px(self) -> u32 {
        (self.bottom_y - self.top_y + 1).max(0) as u32
    }
}

/// 从光标位置向四向扫描高对比边界，自动识别 UI 元素间距（纯离线、无堆分配）。
/// 返回闭区间 `[left_x, right_x]` 与 `[top_y, bottom_y]`（均包含边界内最后一个同区域像素）。
pub(crate) fn measure_contrast_edges(
    rgba: &[u8],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
) -> Option<ContrastEdges> {
    if width < 2 || height < 2 {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    if rgba.len() < w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }
    let ox = x.clamp(0, width as i32 - 1);
    let oy = y.clamp(0, height as i32 - 1);
    let pixel = |px: i32, py: i32| -> [i32; 3] {
        let idx = (py as usize * w + px as usize) * 4;
        [
            i32::from(rgba[idx]),
            i32::from(rgba[idx + 1]),
            i32::from(rgba[idx + 2]),
        ]
    };
    let diff = |a: [i32; 3], b: [i32; 3]| -> i32 {
        (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs()
    };
    const STEP_THRESHOLD: i32 = 36;
    const ORIGIN_THRESHOLD: i32 = 60;
    let origin_rgb = pixel(ox, oy);

    let scan = |dx: i32, dy: i32| -> (i32, i32) {
        let mut prev = origin_rgb;
        let mut cx = ox;
        let mut cy = oy;
        loop {
            let nx = cx + dx;
            let ny = cy + dy;
            if nx < 0 || ny < 0 || nx >= width as i32 || ny >= height as i32 {
                return (cx, cy);
            }
            let cur = pixel(nx, ny);
            if diff(cur, prev) >= STEP_THRESHOLD || diff(cur, origin_rgb) >= ORIGIN_THRESHOLD {
                return (cx, cy);
            }
            prev = cur;
            cx = nx;
            cy = ny;
        }
    };

    let (left_x, _) = scan(-1, 0);
    let (right_x, _) = scan(1, 0);
    let (_, top_y) = scan(0, -1);
    let (_, bottom_y) = scan(0, 1);
    Some(ContrastEdges {
        origin_x: ox,
        origin_y: oy,
        left_x,
        right_x,
        top_y,
        bottom_y,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_or_whitespace_text_is_not_exported() {
        let ops = vec![
            Annotation::Text {
                x: 4.0,
                y: 4.0,
                text: String::new(),
                size: 18.0,
                color: default_color(),
                background: false,
            },
            Annotation::Text {
                x: 8.0,
                y: 8.0,
                text: " \n\t ".into(),
                size: 18.0,
                color: default_color(),
                background: false,
            },
            Annotation::Rect {
                x: 1.0,
                y: 1.0,
                width: 10.0,
                height: 6.0,
                color: default_color(),
                stroke_width: None,
                filled: false,
                dashed: false,
            },
        ];
        let kept = exportable(&ops);
        assert_eq!(kept.len(), 1);
        assert!(matches!(kept[0], Annotation::Rect { .. }));
    }

    #[test]
    fn cancelled_text_never_enters_the_list() {
        let ops: Vec<Annotation> = Vec::new();
        assert!(exportable(&ops).is_empty());
    }

    #[test]
    fn legacy_arrow_json_without_style_fields_defaults() {
        let op: Annotation =
            serde_json::from_str(r#"{"type":"arrow","from":{"x":1,"y":2},"to":{"x":9,"y":8}}"#)
                .unwrap();
        let Annotation::Arrow {
            color,
            stroke_width,
            ..
        } = op
        else {
            panic!("expected arrow");
        };
        assert_eq!(color, DEFAULT_COLOR);
        assert_eq!(stroke_width, None);
    }

    #[test]
    fn legacy_rect_and_text_json_without_style_fields_defaults() {
        let rect: Annotation =
            serde_json::from_str(r#"{"type":"rect","x":0,"y":0,"width":10,"height":4}"#).unwrap();
        assert!(matches!(
            &rect,
            Annotation::Rect {
                color,
                stroke_width: None,
                ..
            } if color == DEFAULT_COLOR
        ));
        let text: Annotation =
            serde_json::from_str(r#"{"type":"text","x":2,"y":2,"text":"hi"}"#).unwrap();
        assert!(matches!(
            &text,
            Annotation::Text { color, size, .. } if color == DEFAULT_COLOR && *size == 22.0
        ));
    }

    #[test]
    fn mosaic_json_with_style_fields_is_still_accepted() {
        let op: Annotation = serde_json::from_str(
            r##"{"type":"mosaic","x":0,"y":0,"width":8,"height":8,"color":"#2563eb"}"##,
        )
        .unwrap();
        assert!(matches!(op, Annotation::Mosaic { block: 12, .. }));
    }

    #[test]
    fn style_fields_serialize_camel_case_and_roundtrip() {
        let op = Annotation::Arrow {
            from: Point { x: 1.0, y: 1.0 },
            to: Point { x: 5.0, y: 5.0 },
            color: "#2563eb".into(),
            stroke_width: Some(5.0),
            bidirectional: false,
            curve_offset: None,
        };
        let json = serde_json::to_string(&op).unwrap();
        assert!(json.contains("\"strokeWidth\":5.0"), "got {json}");
        assert!(json.contains("\"color\":\"#2563eb\""), "got {json}");
        let back: Annotation = serde_json::from_str(&json).unwrap();
        assert_eq!(back, op);
    }

    #[test]
    fn new_variants_roundtrip_camel_case_json() {
        let ops = vec![
            Annotation::Ellipse {
                x: 1.0,
                y: 2.0,
                width: 10.0,
                height: 6.0,
                color: "#2563eb".into(),
                stroke_width: Some(5.0),
                filled: true,
                dashed: false,
            },
            Annotation::Line {
                from: Point { x: 1.0, y: 2.0 },
                to: Point { x: 9.0, y: 8.0 },
                color: "#10b981".into(),
                stroke_width: None,
                dashed: false,
            },
            Annotation::Number {
                x: 3.0,
                y: 4.0,
                value: 7,
                size: 22.0,
                color: DEFAULT_COLOR.into(),
            },
            Annotation::Highlighter {
                points: vec![Point { x: 0.0, y: 0.0 }, Point { x: 4.0, y: 6.0 }],
                color: "#f59e0b".into(),
                stroke_width: Some(3.0),
            },
            Annotation::Pen {
                points: vec![Point { x: 0.0, y: 0.0 }, Point { x: 4.0, y: 6.0 }],
                color: DEFAULT_COLOR.into(),
                stroke_width: None,
            },
            Annotation::Blur {
                x: 0.0,
                y: 0.0,
                width: 20.0,
                height: 12.0,
                sigma: 8.0,
            },
        ];
        for op in ops {
            let json = serde_json::to_string(&op).unwrap();
            assert!(json.contains("\"type\""), "got {json}");
            let back: Annotation = serde_json::from_str(&json).unwrap();
            assert_eq!(back, op, "roundtrip failed for {json}");
        }
    }

    #[test]
    fn new_variants_default_style_fields_when_absent() {
        let line: Annotation =
            serde_json::from_str(r#"{"type":"line","from":{"x":0,"y":0},"to":{"x":3,"y":3}}"#)
                .unwrap();
        assert!(matches!(
            &line,
            Annotation::Line {
                color,
                stroke_width: None,
                ..
            } if color == DEFAULT_COLOR
        ));
        let ellipse: Annotation =
            serde_json::from_str(r#"{"type":"ellipse","x":0,"y":0,"width":8,"height":6}"#).unwrap();
        assert!(matches!(
            &ellipse,
            Annotation::Ellipse {
                color,
                stroke_width: None,
                ..
            } if color == DEFAULT_COLOR
        ));
        let number: Annotation =
            serde_json::from_str(r#"{"type":"number","x":2,"y":2,"value":3}"#).unwrap();
        assert!(matches!(
            &number,
            Annotation::Number { color, size, .. } if color == DEFAULT_COLOR && *size == 22.0
        ));
        let blur: Annotation =
            serde_json::from_str(r#"{"type":"blur","x":0,"y":0,"width":8,"height":8}"#).unwrap();
        assert!(matches!(&blur, Annotation::Blur { sigma, .. } if *sigma > 0.0));
    }

    #[test]
    fn legacy_four_tools_still_parse_with_new_variants_present() {
        // 旧版图元 JSON 必须继续解析；新枚举不得改变既有 tag 与默认值。
        for raw in [
            r#"{"type":"arrow","from":{"x":1,"y":2},"to":{"x":9,"y":8}}"#,
            r#"{"type":"rect","x":0,"y":0,"width":10,"height":4}"#,
            r#"{"type":"mosaic","x":0,"y":0,"width":8,"height":8}"#,
            r#"{"type":"text","x":2,"y":2,"text":"hi"}"#,
        ] {
            let op: Annotation = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert!(op.is_exportable() || matches!(op, Annotation::Text { .. }));
        }
    }

    #[test]
    fn degenerate_new_annotations_are_not_exportable() {
        assert!(!Annotation::Line {
            from: Point { x: 5.0, y: 5.0 },
            to: Point { x: 5.0, y: 5.0 },
            color: default_color(),
            stroke_width: None,
            dashed: false,
        }
        .is_exportable());
        assert!(!Annotation::Ellipse {
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 10.0,
            color: default_color(),
            stroke_width: None,
            filled: false,
            dashed: false,
        }
        .is_exportable());
        assert!(!Annotation::Number {
            x: 1.0,
            y: 1.0,
            value: 0,
            size: 22.0,
            color: default_color(),
        }
        .is_exportable());
        assert!(!Annotation::Pen {
            points: Vec::new(),
            color: default_color(),
            stroke_width: None,
        }
        .is_exportable());
        assert!(!Annotation::Highlighter {
            points: vec![Point { x: 1.0, y: 1.0 }],
            color: default_color(),
            stroke_width: None,
        }
        .is_exportable());
        // 极小模糊选区不产生无效标注。
        assert!(!Annotation::Blur {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            sigma: 8.0,
        }
        .is_exportable());
        assert!(!Annotation::Blur {
            x: 0.0,
            y: 0.0,
            width: 8.0,
            height: 8.0,
            sigma: 0.0,
        }
        .is_exportable());
    }

    #[test]
    fn valid_new_annotations_are_exportable() {
        assert!(Annotation::Highlighter {
            points: vec![Point { x: 0.0, y: 0.0 }, Point { x: 4.0, y: 0.0 }],
            color: default_color(),
            stroke_width: None,
        }
        .is_exportable());
        assert!(Annotation::Blur {
            x: 0.0,
            y: 0.0,
            width: 12.0,
            height: 8.0,
            sigma: 6.0,
        }
        .is_exportable());
        assert!(Annotation::Number {
            x: 1.0,
            y: 1.0,
            value: 1,
            size: 22.0,
            color: default_color(),
        }
        .is_exportable());
    }

    #[test]
    fn r5_variants_roundtrip_camel_case_json() {
        let ops = vec![
            Annotation::Spotlight {
                x: 4.0,
                y: 4.0,
                width: 40.0,
                height: 24.0,
                dim: 0.4,
            },
            Annotation::Magnifier {
                x: 4.0,
                y: 4.0,
                width: 40.0,
                height: 40.0,
                zoom: 4.0,
                color: "#2563eb".into(),
            },
            Annotation::Bubble {
                x: 2.0,
                y: 2.0,
                width: 60.0,
                height: 36.0,
                text: "你好\nworld".into(),
                size: 18.0,
                color: "#10b981".into(),
                tail: None,
            },
            Annotation::Sticker {
                x: 8.0,
                y: 8.0,
                width: 32.0,
                height: 32.0,
                sticker: "star".into(),
            },
            Annotation::Erase {
                x: 1.0,
                y: 2.0,
                width: 20.0,
                height: 10.0,
                color: Some("#111827".into()),
            },
            Annotation::Erase {
                x: 1.0,
                y: 2.0,
                width: 20.0,
                height: 10.0,
                color: None,
            },
        ];
        for op in ops {
            let json = serde_json::to_string(&op).unwrap();
            assert!(json.contains("\"type\""), "got {json}");
            let back: Annotation = serde_json::from_str(&json).unwrap();
            assert_eq!(back, op, "roundtrip failed for {json}");
        }
    }

    #[test]
    fn r5_variants_default_fields_when_absent() {
        let spotlight: Annotation =
            serde_json::from_str(r#"{"type":"spotlight","x":0,"y":0,"width":20,"height":10}"#)
                .unwrap();
        assert!(matches!(
            &spotlight,
            Annotation::Spotlight { dim, .. } if (*dim - DEFAULT_SPOTLIGHT_DIM).abs() < f64::EPSILON
        ));
        let magnifier: Annotation =
            serde_json::from_str(r#"{"type":"magnifier","x":0,"y":0,"width":20,"height":20}"#)
                .unwrap();
        assert!(matches!(
            &magnifier,
            Annotation::Magnifier { zoom, color, .. }
                if (*zoom - DEFAULT_MAGNIFIER_ZOOM).abs() < f64::EPSILON && color == DEFAULT_COLOR
        ));
        let bubble: Annotation =
            serde_json::from_str(r#"{"type":"bubble","x":0,"y":0,"width":40,"height":30}"#)
                .unwrap();
        assert!(matches!(
            &bubble,
            Annotation::Bubble { text, size, color, .. }
                if text.is_empty() && *size == 22.0 && color == DEFAULT_COLOR
        ));
        let erase: Annotation =
            serde_json::from_str(r#"{"type":"erase","x":0,"y":0,"width":10,"height":10}"#).unwrap();
        assert!(matches!(&erase, Annotation::Erase { color: None, .. }));
    }

    #[test]
    fn r5_degenerate_annotations_are_not_exportable() {
        assert!(!Annotation::Spotlight {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 10.0,
            dim: 0.5,
        }
        .is_exportable());
        assert!(!Annotation::Spotlight {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            dim: 0.0,
        }
        .is_exportable());
        assert!(!Annotation::Magnifier {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            zoom: 1.0,
            color: default_color(),
        }
        .is_exportable());
        assert!(!Annotation::Sticker {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            sticker: "  ".into(),
        }
        .is_exportable());
        assert!(!Annotation::Bubble {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            text: "hi".into(),
            size: 22.0,
            color: default_color(),
            tail: None,
        }
        .is_exportable());
        assert!(!Annotation::Erase {
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 10.0,
            color: None,
        }
        .is_exportable());
    }

    #[test]
    fn r5_translated_shifts_new_variants_without_touching_size() {
        let ops = vec![
            Annotation::Spotlight {
                x: 1.0,
                y: 2.0,
                width: 8.0,
                height: 6.0,
                dim: 0.5,
            },
            Annotation::Magnifier {
                x: 1.0,
                y: 2.0,
                width: 8.0,
                height: 6.0,
                zoom: 2.0,
                color: "#2563eb".into(),
            },
            Annotation::Bubble {
                x: 1.0,
                y: 2.0,
                width: 8.0,
                height: 6.0,
                text: "hi".into(),
                size: 22.0,
                color: "#2563eb".into(),
                tail: None,
            },
            Annotation::Sticker {
                x: 1.0,
                y: 2.0,
                width: 8.0,
                height: 8.0,
                sticker: "star".into(),
            },
            Annotation::Erase {
                x: 1.0,
                y: 2.0,
                width: 8.0,
                height: 6.0,
                color: None,
            },
        ];
        for op in &ops {
            let moved = translated(op, 5.0, -3.0);
            match (&op, &moved) {
                (
                    Annotation::Spotlight { x, y, dim, .. },
                    Annotation::Spotlight {
                        x: mx,
                        y: my,
                        dim: mdim,
                        ..
                    },
                ) => {
                    assert_eq!((*mx, *my, *mdim), (x + 5.0, y - 3.0, *dim));
                }
                (
                    Annotation::Magnifier { x, y, zoom, .. },
                    Annotation::Magnifier {
                        x: mx,
                        y: my,
                        zoom: mzoom,
                        ..
                    },
                ) => {
                    assert_eq!((*mx, *my, *mzoom), (x + 5.0, y - 3.0, *zoom));
                }
                (
                    Annotation::Bubble { x, y, text, .. },
                    Annotation::Bubble {
                        x: mx,
                        y: my,
                        text: mtext,
                        ..
                    },
                ) => {
                    assert_eq!((*mx, *my, mtext), (x + 5.0, y - 3.0, text));
                }
                (
                    Annotation::Sticker { x, y, sticker, .. },
                    Annotation::Sticker {
                        x: mx,
                        y: my,
                        sticker: ms,
                        ..
                    },
                ) => {
                    assert_eq!((*mx, *my, ms), (x + 5.0, y - 3.0, sticker));
                }
                (Annotation::Erase { x, y, .. }, Annotation::Erase { x: mx, y: my, .. }) => {
                    assert_eq!((*mx, *my), (x + 5.0, y - 3.0));
                }
                _ => panic!("variant changed shape after translation"),
            }
        }
    }

    #[test]
    fn frame_transform_rotates_rect_bounds_and_swaps_axes() {
        // 源帧 10x4:矩形 (2,1,3,2) 顺时针后 x = h - y - height = 1,y = x = 2,
        // 宽高互换(边界坐标,与像素旋转 (h-1-y, x) 对齐)。
        let cw = FrameTransform::RotateCw { height: 4.0 };
        let (x, y, width, height) = cw.map_bounds(2.0, 1.0, 3.0, 2.0);
        assert_eq!((x, y, width, height), (1.0, 2.0, 2.0, 3.0));

        // 逆时针:矩形 (2,1,3,2) → x = y = 1,y = w - x - width = 5。
        let ccw = FrameTransform::RotateCcw { width: 10.0 };
        let (x, y, width, height) = ccw.map_bounds(2.0, 1.0, 3.0, 2.0);
        assert_eq!((x, y, width, height), (1.0, 5.0, 2.0, 3.0));

        // 裁剪只平移,不改变宽高。
        let crop = FrameTransform::Crop { dx: -4.0, dy: -6.0 };
        let (x, y, width, height) = crop.map_bounds(4.0, 6.0, 5.0, 7.0);
        assert_eq!((x, y, width, height), (0.0, 0.0, 5.0, 7.0));
    }

    #[test]
    fn frame_transform_maps_every_annotation_variant_consistently() {
        let transform = FrameTransform::RotateCw { height: 20.0 };
        let rect = Annotation::Rect {
            x: 2.0,
            y: 3.0,
            width: 4.0,
            height: 5.0,
            color: default_color(),
            stroke_width: None,
            filled: true,
            dashed: false,
        };
        match transformed(&rect, transform) {
            Annotation::Rect {
                x,
                y,
                width,
                height,
                filled,
                ..
            } => {
                assert_eq!((x, y, width, height), (20.0 - 3.0 - 5.0, 2.0, 5.0, 4.0));
                assert!(filled);
            }
            other => panic!("rect changed variant: {other:?}"),
        }

        let arrow = Annotation::Arrow {
            from: Point { x: 1.0, y: 2.0 },
            to: Point { x: 3.0, y: 4.0 },
            color: default_color(),
            stroke_width: Some(2.0),
            bidirectional: true,
            curve_offset: Some((4.0, -2.0)),
        };
        match transformed(&arrow, transform) {
            Annotation::Arrow {
                from,
                to,
                bidirectional,
                curve_offset,
                ..
            } => {
                assert_eq!((from.x, from.y), (18.0, 1.0));
                assert_eq!((to.x, to.y), (16.0, 3.0));
                assert!(bidirectional);
                assert_eq!(curve_offset, Some((2.0, 4.0)));
            }
            other => panic!("arrow changed variant: {other:?}"),
        }

        let polyline = Annotation::Pen {
            points: vec![Point { x: 0.0, y: 0.0 }, Point { x: 20.0, y: 20.0 }],
            color: default_color(),
            stroke_width: None,
        };
        match transformed(&polyline, transform) {
            Annotation::Pen { points, .. } => {
                assert_eq!((points[0].x, points[0].y), (20.0, 0.0));
                assert_eq!((points[1].x, points[1].y), (0.0, 20.0));
            }
            other => panic!("pen changed variant: {other:?}"),
        }

        // 文字锚点按同一仿射映射(不引入旋转属性,保持既有坐标 schema)。
        let text = Annotation::Text {
            x: 5.0,
            y: 6.0,
            text: "字".into(),
            size: 20.0,
            color: default_color(),
            background: true,
        };
        match transformed(&text, transform) {
            Annotation::Text {
                x,
                y,
                text,
                background,
                ..
            } => {
                assert_eq!((x, y, text), (14.0, 5.0, "字".to_string()));
                assert!(background);
            }
            other => panic!("text changed variant: {other:?}"),
        }
    }

    #[test]
    fn frame_transform_crop_round_trips_with_translation() {
        let ops = vec![
            Annotation::Mosaic {
                x: 3.0,
                y: 4.0,
                width: 5.0,
                height: 6.0,
                block: 12,
            },
            Annotation::Number {
                x: 7.0,
                y: 8.0,
                value: 2,
                size: 22.0,
                color: default_color(),
            },
        ];
        let crop = FrameTransform::Crop { dx: -3.0, dy: -4.0 };
        let moved = transformed_all(&ops, crop);
        let restored = transformed_all(&moved, FrameTransform::Crop { dx: 3.0, dy: 4.0 });
        assert_eq!(restored, ops);
    }

    #[test]
    fn r3_extensions_roundtrip_and_transform_accurately() {
        let ops = vec![
            Annotation::Arrow {
                from: Point { x: 10.0, y: 20.0 },
                to: Point { x: 80.0, y: 40.0 },
                color: "#2563eb".into(),
                stroke_width: Some(3.0),
                bidirectional: true,
                curve_offset: Some((0.0, -24.0)),
            },
            Annotation::Rect {
                x: 10.0,
                y: 12.0,
                width: 40.0,
                height: 20.0,
                color: "#10b981".into(),
                stroke_width: Some(2.0),
                filled: false,
                dashed: true,
            },
            Annotation::Bubble {
                x: 20.0,
                y: 30.0,
                width: 80.0,
                height: 40.0,
                text: "hi".into(),
                size: 18.0,
                color: DEFAULT_COLOR.into(),
                tail: Some((120.0, 50.0)),
            },
            Annotation::Ruler {
                x1: 10.0,
                y1: 20.0,
                x2: 110.0,
                y2: 20.0,
                color: "#e11d48".into(),
                scale_factor: 2.0,
            },
        ];
        for op in &ops {
            let json = serde_json::to_string(op).unwrap();
            let back: Annotation = serde_json::from_str(&json).unwrap();
            assert_eq!(&back, op);
            assert!(op.is_exportable());
        }
        // 旋转 4 次 90° 回到原位
        let (w, h) = (200.0, 120.0);
        let mut current = ops.clone();
        let mut cur_h = h;
        let mut cur_w = w;
        for _ in 0..4 {
            current = transformed_all(&current, FrameTransform::RotateCw { height: cur_h });
            std::mem::swap(&mut cur_w, &mut cur_h);
        }
        assert_eq!(current, ops);
        assert_eq!(format_ruler_label(200.0, 0.0, 2.0), "200px (100pt)");
        assert_eq!(format_ruler_label(100.0, 0.0, 1.0), "100px");
    }

    #[test]
    fn contrast_edge_scanner_detects_box_boundaries() {
        // 1. 40x20 浅灰底，中间 x=10..30（宽 20px）, y=5..15（高 10px）放一块深色按钮
        let (w, h) = (40u32, 20u32);
        let mut rgba = vec![240u8; (w * h * 4) as usize];
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        // 纯色全画布：边界应精确覆盖 0..=39 (40px) 与 0..=19 (20px)
        let full = measure_contrast_edges(&rgba, w, h, 20, 10).expect("full edges");
        assert_eq!((full.left_x, full.right_x), (0, 39));
        assert_eq!((full.top_y, full.bottom_y), (0, 19));
        assert_eq!(full.horizontal_px(), 40);
        assert_eq!(full.vertical_px(), 20);

        for y in 5..15 {
            for x in 10..30 {
                let idx = ((y * w + x) * 4) as usize;
                rgba[idx..idx + 3].copy_from_slice(&[20, 40, 80]);
            }
        }
        let edges = measure_contrast_edges(&rgba, w, h, 20, 10).expect("edges");
        assert_eq!((edges.left_x, edges.right_x), (10, 29));
        assert_eq!((edges.top_y, edges.bottom_y), (5, 14));
        assert_eq!(edges.horizontal_px(), 20);
        assert_eq!(edges.vertical_px(), 10);

        // 2. 两按钮间距测量：左按钮 x=0..10，右按钮 x=30..40，中间空白 x=10..30 应精确为 20px
        let mut gap_rgba = vec![240u8; (w * h * 4) as usize];
        for px in gap_rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        for y in 0..h {
            for x in (0..10).chain(30..40) {
                let idx = ((y * w + x) * 4) as usize;
                gap_rgba[idx..idx + 3].copy_from_slice(&[20, 40, 80]);
            }
        }
        let gap = measure_contrast_edges(&gap_rgba, w, h, 20, 10).expect("gap edges");
        assert_eq!((gap.left_x, gap.right_x), (10, 29));
        assert_eq!(gap.horizontal_px(), 20);
        assert_eq!(gap.vertical_px(), 20);
    }
}
