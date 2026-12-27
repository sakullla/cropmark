pub mod blur;
mod mosaic;
pub mod raster;
pub mod stickers;

pub use raster::parse_hex_color;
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

/// R3:自由画笔马赛克/模糊的默认半径与允许范围（物理像素）。
pub const DEFAULT_BRUSH_RADIUS: f64 = 16.0;
pub const MIN_BRUSH_RADIUS: f64 = 4.0;
pub const MAX_BRUSH_RADIUS: f64 = 96.0;

/// R3:矩形圆角半径上限（物理像素）。
pub const MAX_RECT_CORNER_RADIUS: f64 = 128.0;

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
        /// R3:矩形圆角半径（物理像素），0 表示直角。
        #[serde(default)]
        corner_radius: f64,
    },
    Mosaic {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_block")]
        block: u32,
    },
    /// R3:自由画笔马赛克涂抹路径。
    MosaicBrush {
        points: Vec<Point>,
        #[serde(default = "default_brush_radius")]
        radius: f64,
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
        /// R3:高对比文字外描边开关。
        #[serde(default)]
        stroke: bool,
        /// R3:文字柔和投影开关。
        #[serde(default)]
        shadow: bool,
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
    /// R3:自由画笔高斯模糊涂抹路径。
    BlurBrush {
        points: Vec<Point>,
        #[serde(default = "default_brush_radius")]
        radius: f64,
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

fn default_brush_radius() -> f64 {
    DEFAULT_BRUSH_RADIUS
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
            Self::MosaicBrush {
                points,
                radius,
                block,
            } => {
                !points.is_empty()
                    && radius.is_finite()
                    && *radius >= 1.0
                    && *block >= 2
                    && (points.len() == 1 || polyline_length(points) >= 0.5)
            }
            Self::BlurBrush {
                points,
                radius,
                sigma,
            } => {
                !points.is_empty()
                    && radius.is_finite()
                    && *radius >= 1.0
                    && sigma.is_finite()
                    && *sigma > 0.0
                    && (points.len() == 1 || polyline_length(points) >= 0.5)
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
            corner_radius,
        } => Annotation::Rect {
            x: x + dx,
            y: y + dy,
            width: *width,
            height: *height,
            color: color.clone(),
            stroke_width: *stroke_width,
            filled: *filled,
            dashed: *dashed,
            corner_radius: *corner_radius,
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
        Annotation::MosaicBrush {
            points: polyline,
            radius,
            block,
        } => Annotation::MosaicBrush {
            points: points(polyline),
            radius: *radius,
            block: *block,
        },
        Annotation::Text {
            x,
            y,
            text,
            size,
            color,
            background,
            stroke,
            shadow,
        } => Annotation::Text {
            x: x + dx,
            y: y + dy,
            text: text.clone(),
            size: *size,
            color: color.clone(),
            background: *background,
            stroke: *stroke,
            shadow: *shadow,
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
        Annotation::BlurBrush {
            points: polyline,
            radius,
            sigma,
        } => Annotation::BlurBrush {
            points: points(polyline),
            radius: *radius,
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
    FlipHorizontal { width: f64 },
    FlipVertical { height: f64 },
    Crop { dx: f64, dy: f64 },
}

impl FrameTransform {
    pub fn map_point(self, x: f64, y: f64) -> (f64, f64) {
        match self {
            Self::RotateCw { height } => (height - y, x),
            Self::RotateCcw { width } => (y, width - x),
            Self::FlipHorizontal { width } => (width - x, y),
            Self::FlipVertical { height } => (x, height - y),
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
    /// 向量（相对位移）的旋转/翻转映射：用于弯曲箭头 `curve_offset` 跟随变换。
    pub fn map_vector(self, vx: f64, vy: f64) -> (f64, f64) {
        match self {
            Self::RotateCw { .. } => (-vy, vx),
            Self::RotateCcw { .. } => (vy, -vx),
            Self::FlipHorizontal { .. } => (-vx, vy),
            Self::FlipVertical { .. } => (vx, -vy),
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
            corner_radius,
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
                corner_radius: *corner_radius,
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
        Annotation::MosaicBrush {
            points: polyline,
            radius,
            block,
        } => Annotation::MosaicBrush {
            points: points(polyline),
            radius: *radius,
            block: *block,
        },
        Annotation::Text {
            x,
            y,
            text,
            size,
            color,
            background,
            stroke,
            shadow,
        } => {
            let (x, y) = transform.map_point(*x, *y);
            Annotation::Text {
                x,
                y,
                text: text.clone(),
                size: *size,
                color: color.clone(),
                background: *background,
                stroke: *stroke,
                shadow: *shadow,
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
        Annotation::BlurBrush {
            points: polyline,
            radius,
            sigma,
        } => Annotation::BlurBrush {
            points: points(polyline),
            radius: *radius,
            sigma: *sigma,
        },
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
pub fn text_background_color(fg: [u8; 4]) -> [u8; 4] {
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

/// R3:计算文字描边的高对比色（深字配白描边，浅字配深墨描边），预览与导出同源。
pub fn text_stroke_color(fg: [u8; 4]) -> [u8; 4] {
    let luma = 0.299 * f32::from(fg[0]) + 0.587 * f32::from(fg[1]) + 0.114 * f32::from(fg[2]);
    if luma > 135.0 {
        [0x11, 0x18, 0x27, fg[3]]
    } else {
        [0xff, 0xff, 0xff, fg[3]]
    }
}

/// 气泡尾尖附着的矩形边，用于绘边时避开尾尖开口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BubbleEdge {
    Bottom,
    Top,
    Left,
    Right,
}

/// 气泡归一化主体与尾尖几何：预览、导出、命中与手柄共用同一计算，确保严格 WYSIWYG。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BubbleGeometry {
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

pub fn bubble_geometry(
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
pub fn arrow_control_point(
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
pub fn arrow_curve_midpoint(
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
pub fn sample_arrow_points(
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
pub fn format_ruler_label(dx: f64, dy: f64, scale_factor: f64) -> String {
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
pub struct ContrastEdges {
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
pub fn measure_contrast_edges(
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

/// 样式预设（颜色/线宽/字号），涵盖亮/暗背景常用高对比色（含紫与纯白）。
pub const STYLE_COLORS: [&str; 7] = [
    "#e11d48", "#2563eb", "#f59e0b", "#10b981", "#7c3aed", "#111827", "#ffffff",
];
pub const STYLE_WIDTHS: [f64; 3] = [2.0, 3.0, 5.0];
pub const STYLE_TEXT_SIZES: [f64; 3] = [14.0, 22.0, 32.0];
pub const DEFAULT_TEXT_SIZE: f64 = 22.0;
pub const STICKER_IDS: [&str; 6] = ["star", "heart", "check", "cross", "exclaim", "smile"];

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
    cropmark_core::i18n::t(key)
}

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
    fn annotate_transforms_and_exportable_filtering() {
        let arrow = Annotation::Arrow {
            from: Point { x: 10.0, y: 20.0 },
            to: Point { x: 40.0, y: 50.0 },
            color: DEFAULT_COLOR.into(),
            stroke_width: Some(3.0),
            bidirectional: false,
            curve_offset: Some((5.0, -3.0)),
        };
        let rect = Annotation::Rect {
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
            color: DEFAULT_COLOR.into(),
            stroke_width: None,
            filled: false,
            dashed: false,
            corner_radius: 8.0,
        };
        let empty_text = Annotation::Text {
            x: 5.0,
            y: 5.0,
            text: "   ".into(),
            size: 20.0,
            color: DEFAULT_COLOR.into(),
            background: false,
            stroke: false,
            shadow: false,
        };
        assert!(arrow.is_exportable());
        assert!(rect.is_exportable());
        assert!(!empty_text.is_exportable());

        let cw = transformed_all(&[arrow.clone(), rect.clone()], FrameTransform::RotateCw { height: 100.0 });
        let back = transformed_all(&cw, FrameTransform::RotateCcw { width: 100.0 });
        assert_eq!(back, vec![arrow.clone(), rect.clone()]);

        let fh = transformed_all(
            &[arrow.clone(), rect.clone()],
            FrameTransform::FlipHorizontal { width: 200.0 },
        );
        if let Annotation::Rect { x, y, width, height, corner_radius, .. } = &fh[1] {
            assert_eq!((*x, *y, *width, *height, *corner_radius), (160.0, 20.0, 30.0, 40.0, 8.0));
        } else {
            panic!("expected Rect");
        }
        assert_eq!(
            transformed_all(&fh, FrameTransform::FlipHorizontal { width: 200.0 }),
            vec![arrow.clone(), rect.clone()]
        );

        let fv = transformed_all(
            &[arrow.clone(), rect.clone()],
            FrameTransform::FlipVertical { height: 100.0 },
        );
        if let Annotation::Rect { x, y, width, height, .. } = &fv[1] {
            assert_eq!((*x, *y, *width, *height), (10.0, 40.0, 30.0, 40.0));
        } else {
            panic!("expected Rect");
        }
        assert_eq!(
            transformed_all(&fv, FrameTransform::FlipVertical { height: 100.0 }),
            vec![arrow, rect.clone()]
        );

        // Brush variants & flip transforms
        let brush = Annotation::MosaicBrush {
            points: vec![Point { x: 10.0, y: 10.0 }, Point { x: 30.0, y: 20.0 }],
            radius: 12.0,
            block: 10,
        };
        assert!(brush.is_exportable());
        let brush_fh = transformed(&brush, FrameTransform::FlipHorizontal { width: 100.0 });
        assert_eq!(transformed(&brush_fh, FrameTransform::FlipHorizontal { width: 100.0 }), brush);

        let blur_brush = Annotation::BlurBrush {
            points: vec![Point { x: 12.0, y: 16.0 }, Point { x: 40.0, y: 52.0 }],
            radius: 14.0,
            sigma: 8.0,
        };
        assert!(blur_brush.is_exportable());
        let blur_fv = transformed(&blur_brush, FrameTransform::FlipVertical { height: 100.0 });
        assert_eq!(transformed(&blur_fv, FrameTransform::FlipVertical { height: 100.0 }), blur_brush);

        let cropped = transformed(&rect, FrameTransform::Crop { dx: -5.0, dy: -10.0 });
        if let Annotation::Rect { x, y, width, height, .. } = cropped {
            assert_eq!((x, y, width, height), (5.0, 10.0, 30.0, 40.0));
        } else {
            panic!("expected Rect");
        }
    }
}
