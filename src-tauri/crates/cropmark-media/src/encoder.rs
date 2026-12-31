//! R3 录制编码器:GIF、动画 WebP 与 MP4(H.264)。
//!
//! 三个编码器都只写调用方给出的临时文件,不把整段录制留在内存里:
//! - GIF 用 `gif` 逐帧写盘;
//! - 动画 WebP 逐帧用现有直接依赖 `webp` 编码成 VP8,再按 WebP RIFF 容器
//!   规范流式追加 ANMF 帧;`webp::AnimEncoder` 的前端 API 会借用并缓存全部
//!   原始帧,30 分钟上限下内存不可接受,因此这里直接写容器;
//! - MP4 用构建期随包编译的 `openh264` 编码 H.264,再经纯 Rust `mp4` muxer
//!   写出;两者都不在运行时下载任何资源。
//!
//! 编码失败返回 `RecordError`,临时文件由 `Drop` 清理(成功收尾后除外)。

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cropmark_core::buffer::Frame;

pub use cropmark_core::record::{
    validate_region, RecordConfig, RecordError, RecordFormat, RecordRegion,
};

/// NeuQuant 量化速度(1 最慢最好、30 最快);录制按实时性优先取中间偏快。
const GIF_SPEED: i32 = 10;

/// 按脏矩形像素规模自适应选择 NeuQuant 采样步长：小面积差分块像素本就很少，
/// 步长降到 1 几乎无耗时且避免漏采小块颜色导致色偏。
fn gif_neuquant_speed(pixel_count: usize) -> i32 {
    if pixel_count <= 16_384 {
        1
    } else if pixel_count <= 65_536 {
        3
    } else {
        GIF_SPEED
    }
}

/// 逐帧编码接口。`finish` 成功后才保留临时文件,失败或未收尾时由 `Drop` 清理。
/// `end_ms` 是不含暂停的录制结束时刻,最后一帧的持续时间补到这个时刻。
pub trait FrameEncoder: Send {
    fn push(&mut self, frame: &Frame, timestamp_ms: u64) -> Result<(), RecordError>;
    fn finish(self: Box<Self>, end_ms: u64) -> Result<(), RecordError>;
    fn temp_path(&self) -> &Path;
}

/// 打开指定格式的编码器并创建临时文件。区域尺寸在打开前校验,
/// 打开失败不会留下文件。
pub fn open(
    config: &RecordConfig,
    region: RecordRegion,
) -> Result<Box<dyn FrameEncoder>, RecordError> {
    validate_region(config.format, region)?;
    match config.format {
        RecordFormat::Gif => Ok(Box::new(GifEncoder::new(config, region)?)),
        RecordFormat::Webp => Ok(Box::new(WebpEncoder::new(config, region)?)),
        RecordFormat::Mp4 => Ok(Box::new(Mp4Encoder::new(config, region)?)),
    }
}

/// 质量档位 → H.264 量化范围(QP 越小画质越高)。沿用现有质量档位语义:
/// 高/中/低三档分别对应不同 QP 区间,录制关闭跳帧时由质量模式控制画质。
pub fn qp_range_for_quality(quality: u8) -> (u8, u8) {
    match quality.clamp(1, 100) {
        80..=100 => (10, 28),
        65..=79 => (18, 34),
        _ => (26, 42),
    }
}

/// 毫秒时间戳落到 GIF 厘秒网格。总时长与墙钟的差不超过 10ms,小于一帧。
fn gif_cs(timestamp_ms: u64) -> u64 {
    timestamp_ms / 10
}

/// 录制临时文件前缀:启动清理按此前缀识别遗留产物,命名与识别必须同源。
pub const TEMP_FILE_PREFIX: &str = "cropmark-recording-";

fn temp_path(format: RecordFormat) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    std::env::temp_dir().join(format!(
        "{TEMP_FILE_PREFIX}{}-{stamp}-{sequence}.{}",
        std::process::id(),
        format.extension()
    ))
}

fn create_file(path: &Path) -> Result<File, RecordError> {
    File::create(path).map_err(|error| RecordError::TempIo(error.to_string()))
}

fn encode_error(detail: impl Into<String>) -> RecordError {
    RecordError::Encode(detail.into())
}

fn check_frame(frame: &Frame, width: u32, height: u32) -> Result<(), RecordError> {
    let expected = width as usize * height as usize * 4;
    if frame.width != width || frame.height != height || frame.rgba.len() != expected {
        return Err(encode_error("frame size mismatch"));
    }
    Ok(())
}

/// 取出 RGB,不把整帧铺到白底上。
/// 不透明像素保持裁剪后的屏幕颜色;带透明的像素只保留该像素自己的颜色,
/// 不用白色替换整帧。
fn frame_rgb(frame: &Frame) -> Result<Vec<u8>, RecordError> {
    let mut rgb = Vec::with_capacity(frame.width as usize * frame.height as usize * 3);
    for pixel in frame.rgba.chunks_exact(4) {
        rgb.extend_from_slice(&[pixel[0], pixel[1], pixel[2]]);
    }
    Ok(rgb)
}

/// 帧间变化包围盒（像素坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirtyRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// 计算前后两帧 RGB 的变化脏矩形；完全相同时返回 `None`。
/// `even_align = true` 时将左上角向下对齐到偶数像素、右下角向上对齐到偶数像素（钳制在画布内），
/// 满足 WebP `ANMF` 块 2px 步进坐标规范并避免 YUV 4:2:0 奇数边缘色度伪影。
fn compute_dirty_rect(
    prev_rgb: &[u8],
    curr_rgb: &[u8],
    width: u32,
    height: u32,
    even_align: bool,
) -> Option<DirtyRect> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.checked_mul(3)?;
    let total = row_bytes.checked_mul(h)?;
    if prev_rgb.len() < total || curr_rgb.len() < total || w == 0 || h == 0 {
        return None;
    }

    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;

    for y in 0..h {
        let row_start = y * row_bytes;
        let row_end = row_start + row_bytes;
        let prev_row = &prev_rgb[row_start..row_end];
        let curr_row = &curr_rgb[row_start..row_end];
        if prev_row == curr_row {
            continue;
        }
        if y < min_y {
            min_y = y;
        }
        max_y = y;
        for x in 0..w {
            let p = x * 3;
            if prev_row[p..p + 3] != curr_row[p..p + 3] {
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
            }
        }
    }

    if min_y > max_y || min_x > max_x {
        return None;
    }

    let (x0, y0, x1, y1) = if even_align {
        let x0 = (min_x as u32) & !1;
        let y0 = (min_y as u32) & !1;
        let x1 = (((max_x as u32) + 2) & !1).min(width).max(x0 + 1);
        let y1 = (((max_y as u32) + 2) & !1).min(height).max(y0 + 1);
        (x0, y0, x1, y1)
    } else {
        (
            min_x as u32,
            min_y as u32,
            (max_x as u32) + 1,
            (max_y as u32) + 1,
        )
    };

    Some(DirtyRect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

/// 从整帧 RGB 中提取脏矩形子块像素。
fn extract_rgb_subrect(rgb: &[u8], canvas_width: u32, rect: DirtyRect) -> Vec<u8> {
    let mut out = Vec::with_capacity(rect.width as usize * rect.height as usize * 3);
    let src_stride = canvas_width as usize * 3;
    let copy_bytes = rect.width as usize * 3;
    let x_bytes = rect.x as usize * 3;
    for row in rect.y..(rect.y + rect.height) {
        let start = row as usize * src_stride + x_bytes;
        out.extend_from_slice(&rgb[start..start + copy_bytes]);
    }
    out
}

// ---------------------------------------------------------------------------
// GIF
// ---------------------------------------------------------------------------

/// GIF 质量档位对应的量化参数（R7/R9）：
/// - High (>= 80): 整块变化帧用全 256 色 NeuQuant，含透明复用像素的差分帧用
///   255 变更色 + 1 独立透明索引的 5-bit 中位切分量化（避免 4 通道 NeuQuant
///   在少透明像素 + >256 色场景把深色/黑色不透明像素误映射为透明索引）；
/// - Medium (65..80): 64 色中位切分自适应调色板（6-bit LZW + 192B 局部色表）；
/// - Low (< 65): 20 色中位切分自适应调色板（5-bit LZW + 60B 局部色表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GifQualityMode {
    High,
    Medium,
    Low,
}

impl GifQualityMode {
    fn from_quality(quality: u8) -> Self {
        match quality.clamp(1, 100) {
            80..=100 => Self::High,
            65..=79 => Self::Medium,
            _ => Self::Low,
        }
    }

    fn max_colors(self) -> usize {
        match self {
            Self::High => 256,
            Self::Medium => 64,
            Self::Low => 20,
        }
    }

    fn channel_shift(self) -> u8 {
        match self {
            Self::High => 3,
            Self::Medium => 4, // 4-bit per channel (16 levels) -> 更佳 LZW 行程压缩
            Self::Low => 5,    // 3-bit per channel (8 levels) -> 极致小体积
        }
    }
}

/// 纯 Rust 中位切分调色板量化器：按质量档位缩减色表与 LZW 位宽，
/// 保证中/低画质 GIF 文件体积严格且可观察地小于高画质。
/// 当 `changed_mask` 为 `Some` 时仅量化变化像素，并为未变化像素预留透明索引复用上一帧画布。
fn quantize_rgb_median_cut_masked(
    rgb: &[u8],
    changed_mask: Option<&[bool]>,
    mode: GifQualityMode,
) -> (Vec<u8>, Vec<u8>, Option<u8>) {
    let px_count = rgb.len() / 3;
    let shift = mode.channel_shift();
    let levels = 1usize << (8 - shift);
    let total_bins = levels * levels * levels;
    let mut counts = vec![0u32; total_bins];
    let mut sum_r = vec![0u64; total_bins];
    let mut sum_g = vec![0u64; total_bins];
    let mut sum_b = vec![0u64; total_bins];

    for (i, px) in rgb.chunks_exact(3).enumerate() {
        if changed_mask.is_some_and(|mask| !mask[i]) {
            continue;
        }
        let r = (px[0] >> shift) as usize;
        let g = (px[1] >> shift) as usize;
        let b = (px[2] >> shift) as usize;
        let bin = (r * levels + g) * levels + b;
        counts[bin] += 1;
        sum_r[bin] += u64::from(px[0]);
        sum_g[bin] += u64::from(px[1]);
        sum_b[bin] += u64::from(px[2]);
    }

    #[derive(Clone, Copy)]
    struct Bin {
        id: usize,
        r: u8,
        g: u8,
        b: u8,
        count: u32,
    }

    let mut active: Vec<Bin> = Vec::new();
    for (id, &count) in counts.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let c = u64::from(count);
        active.push(Bin {
            id,
            r: (sum_r[id] / c) as u8,
            g: (sum_g[id] / c) as u8,
            b: (sum_b[id] / c) as u8,
            count,
        });
    }

    if active.is_empty() {
        let transparent = changed_mask.map(|_| 0u8);
        return (vec![0u8; px_count], vec![0, 0, 0], transparent);
    }

    let has_transparent = changed_mask.is_some();
    let max_colors = if has_transparent {
        mode.max_colors().saturating_sub(1).clamp(1, 255)
    } else {
        mode.max_colors().clamp(2, 256)
    };
    let mut boxes: Vec<Vec<Bin>> = vec![active];
    while boxes.len() < max_colors {
        let split_idx = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.len() > 1)
            .max_by_key(|(_, b)| {
                let (mut r0, mut r1) = (255u8, 0u8);
                let (mut g0, mut g1) = (255u8, 0u8);
                let (mut b0, mut b1) = (255u8, 0u8);
                let mut total = 0u64;
                for item in b.iter() {
                    r0 = r0.min(item.r);
                    r1 = r1.max(item.r);
                    g0 = g0.min(item.g);
                    g1 = g1.max(item.g);
                    b0 = b0.min(item.b);
                    b1 = b1.max(item.b);
                    total += u64::from(item.count);
                }
                let span = u64::from((r1 - r0).max(g1 - g0).max(b1 - b0));
                span.saturating_mul(total.max(1))
            })
            .map(|(idx, _)| idx);
        let Some(idx) = split_idx else {
            break;
        };
        let mut bucket = boxes.swap_remove(idx);
        let (mut r0, mut r1) = (255u8, 0u8);
        let (mut g0, mut g1) = (255u8, 0u8);
        let (mut b0, mut b1) = (255u8, 0u8);
        for item in &bucket {
            r0 = r0.min(item.r);
            r1 = r1.max(item.r);
            g0 = g0.min(item.g);
            g1 = g1.max(item.g);
            b0 = b0.min(item.b);
            b1 = b1.max(item.b);
        }
        let dr = r1 - r0;
        let dg = g1 - g0;
        let db = b1 - b0;
        if dr >= dg && dr >= db {
            bucket.sort_unstable_by_key(|item| item.r);
        } else if dg >= db {
            bucket.sort_unstable_by_key(|item| item.g);
        } else {
            bucket.sort_unstable_by_key(|item| item.b);
        }
        let total: u64 = bucket.iter().map(|item| u64::from(item.count)).sum();
        let half = total / 2;
        let mut acc = 0u64;
        let mut mid = 1usize;
        for (i, item) in bucket.iter().enumerate() {
            acc += u64::from(item.count);
            if acc >= half {
                mid = (i + 1).clamp(1, bucket.len() - 1);
                break;
            }
        }
        let right = bucket.split_off(mid);
        boxes.push(bucket);
        boxes.push(right);
    }

    let extra = usize::from(has_transparent);
    let mut palette = Vec::with_capacity((boxes.len() + extra) * 3);
    let mut bin_to_index = vec![0u8; total_bins];
    for (color_idx, bucket) in boxes.iter().enumerate() {
        let mut tr = 0u64;
        let mut tg = 0u64;
        let mut tb = 0u64;
        let mut total = 0u64;
        for item in bucket {
            let c = u64::from(item.count);
            tr += u64::from(item.r) * c;
            tg += u64::from(item.g) * c;
            tb += u64::from(item.b) * c;
            total += c;
            bin_to_index[item.id] = color_idx as u8;
        }
        let denom = total.max(1);
        palette.push((tr / denom) as u8);
        palette.push((tg / denom) as u8);
        palette.push((tb / denom) as u8);
    }

    let transparent_idx = if has_transparent {
        let idx = boxes.len() as u8;
        palette.extend_from_slice(&[0, 0, 0]);
        Some(idx)
    } else {
        None
    };

    let mut indices = Vec::with_capacity(px_count);
    for (i, px) in rgb.chunks_exact(3).enumerate() {
        if let Some(t_idx) = transparent_idx {
            if changed_mask.is_some_and(|mask| !mask[i]) {
                indices.push(t_idx);
                continue;
            }
        }
        let r = (px[0] >> shift) as usize;
        let g = (px[1] >> shift) as usize;
        let b = (px[2] >> shift) as usize;
        let bin = (r * levels + g) * levels + b;
        indices.push(bin_to_index[bin]);
    }
    (indices, palette, transparent_idx)
}

struct GifEncoder {
    encoder: Option<gif::Encoder<BufWriter<File>>>,
    path: PathBuf,
    width: u16,
    height: u16,
    quality_mode: GifQualityMode,
    /// 上一帧的 RGB 与它开始覆盖的录制时刻。持续时间要等下一帧才知道。
    pending: Option<Vec<u8>>,
    /// 已写入 GIF 流中的上一帧完整 RGB，用于帧间脏矩形裁剪与透明复用。
    last_written: Option<Vec<u8>>,
    /// 已经写进文件的厘秒终点,用来把各帧对齐到同一条墙钟网格。
    written_cs: u64,
    finished: bool,
}

impl GifEncoder {
    fn new(config: &RecordConfig, region: RecordRegion) -> Result<Self, RecordError> {
        let path = temp_path(RecordFormat::Gif);
        let file = create_file(&path)?;
        let width = region.width as u16;
        let height = region.height as u16;
        let mut encoder = gif::Encoder::new(BufWriter::new(file), width, height, &[])
            .map_err(|error| encode_error(error.to_string()))?;
        encoder
            .set_repeat(gif::Repeat::Infinite)
            .map_err(|error| encode_error(error.to_string()))?;
        Ok(Self {
            encoder: Some(encoder),
            path,
            width,
            height,
            quality_mode: GifQualityMode::from_quality(config.quality),
            pending: None,
            last_written: None,
            written_cs: 0,
            finished: false,
        })
    }

    fn write_rgb(&mut self, rgb: &[u8], delay_cs: u16) -> Result<(), RecordError> {
        let canvas_w = u32::from(self.width);
        let canvas_h = u32::from(self.height);
        let mut gif_frame = if let Some(prev) = self.last_written.as_deref() {
            match compute_dirty_rect(prev, rgb, canvas_w, canvas_h, false) {
                None => {
                    // 与已写画布完全一致：写最小 1×1 透明占位帧保持画布内容。
                    gif::Frame::from_palette_pixels(1, 1, vec![0], vec![0, 0, 0], Some(0))
                }
                Some(rect) => {
                    let sub_w = rect.width as u16;
                    let sub_h = rect.height as u16;
                    let sub_pixels = rect.width as usize * rect.height as usize;
                    let stride = canvas_w as usize * 3;
                    let mut has_unchanged = false;

                    let mut sub_rgb = Vec::with_capacity(sub_pixels * 3);
                    let mut changed_mask = Vec::with_capacity(sub_pixels);
                    for row in rect.y..(rect.y + rect.height) {
                        let row_off = row as usize * stride;
                        for col in rect.x..(rect.x + rect.width) {
                            let p = row_off + col as usize * 3;
                            let curr_px = &rgb[p..p + 3];
                            let changed = curr_px != &prev[p..p + 3];
                            if !changed {
                                has_unchanged = true;
                            }
                            changed_mask.push(changed);
                            sub_rgb.extend_from_slice(curr_px);
                        }
                    }

                    let mut frame = match self.quality_mode {
                        GifQualityMode::High if !has_unchanged => {
                            let speed = gif_neuquant_speed(sub_pixels);
                            gif::Frame::from_rgb_speed(sub_w, sub_h, &sub_rgb, speed)
                        }
                        _ => {
                            // 含未变像素时必须使用严格隔离的透明索引：4 通道 NeuQuant
                            // (`from_rgba_speed`) 在 >256 色 + 少量未变像素时会把 `[0,0,0,0]`
                            // 吸附到深色/黑色不透明神经元，导致大面积深色残影。
                            let (indices, palette, transparent) = quantize_rgb_median_cut_masked(
                                &sub_rgb,
                                has_unchanged.then_some(changed_mask.as_slice()),
                                self.quality_mode,
                            );
                            gif::Frame::from_palette_pixels(
                                sub_w,
                                sub_h,
                                indices,
                                palette,
                                transparent,
                            )
                        }
                    };
                    frame.left = rect.x as u16;
                    frame.top = rect.y as u16;
                    frame
                }
            }
        } else {
            match self.quality_mode {
                GifQualityMode::High => {
                    gif::Frame::from_rgb_speed(self.width, self.height, rgb, GIF_SPEED)
                }
                GifQualityMode::Medium | GifQualityMode::Low => {
                    let (indices, palette, transparent) =
                        quantize_rgb_median_cut_masked(rgb, None, self.quality_mode);
                    gif::Frame::from_palette_pixels(
                        self.width,
                        self.height,
                        indices,
                        palette,
                        transparent,
                    )
                }
            }
        };
        gif_frame.dispose = gif::DisposalMethod::Keep;
        gif_frame.delay = delay_cs.max(1);
        self.encoder
            .as_mut()
            .ok_or_else(|| encode_error("gif encoder already finished"))?
            .write_frame(&gif_frame)
            .map_err(|error| encode_error(error.to_string()))?;
        match self.last_written.as_mut() {
            Some(buf) => {
                buf.clear();
                buf.extend_from_slice(rgb);
            }
            None => self.last_written = Some(rgb.to_vec()),
        }
        Ok(())
    }
}

impl FrameEncoder for GifEncoder {
    fn push(&mut self, frame: &Frame, timestamp_ms: u64) -> Result<(), RecordError> {
        check_frame(frame, u32::from(self.width), u32::from(self.height))?;
        let rgb = frame_rgb(frame)?;
        // 第一帧从 0 开始覆盖,抓第一帧花掉的时间也算进成片。
        let timestamp_ms = if self.pending.is_none() {
            0
        } else {
            timestamp_ms
        };
        if let Some(pending) = self.pending.take() {
            let end_cs = gif_cs(timestamp_ms);
            if pending == rgb && end_cs.saturating_sub(self.written_cs) < u64::from(u16::MAX / 2) {
                // 连续完全相同帧合并持续时间，避免写出多余帧头。
                self.pending = Some(pending);
            } else if end_cs > self.written_cs {
                let delay = u16::try_from(end_cs - self.written_cs).unwrap_or(u16::MAX);
                self.write_rgb(&pending, delay)?;
                self.written_cs = end_cs;
                self.pending = Some(rgb);
            } else {
                // 仍落在同一厘秒:保留更新的画面,持续时间继续留给后面的帧。
                self.pending = Some(rgb);
            }
        } else {
            self.pending = Some(rgb);
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>, end_ms: u64) -> Result<(), RecordError> {
        let Some(pending) = self.pending.take() else {
            return Err(RecordError::Empty);
        };
        let end_cs = gif_cs(end_ms);
        // 厘秒网格可能让最后一档为 0;补 1 个厘秒,和墙钟的差仍不超过一帧。
        let delay =
            u16::try_from(end_cs.saturating_sub(self.written_cs).max(1)).unwrap_or(u16::MAX);
        self.write_rgb(&pending, delay)?;
        let encoder = self
            .encoder
            .take()
            .ok_or_else(|| encode_error("gif encoder already finished"))?;
        let mut writer = encoder
            .into_inner()
            .map_err(|error| encode_error(error.to_string()))?;
        writer
            .flush()
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        self.finished = true;
        Ok(())
    }

    fn temp_path(&self) -> &Path {
        &self.path
    }
}

impl Drop for GifEncoder {
    fn drop(&mut self) {
        self.encoder = None;
        if !self.finished {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// ---------------------------------------------------------------------------
// 动画 WebP
// ---------------------------------------------------------------------------

struct WebpEncoder {
    writer: Option<AnimatedWebpWriter>,
    path: PathBuf,
    width: u32,
    height: u32,
    quality: u8,
    /// 下一帧的时长要等下一帧时间戳才知道:先压一帧,收尾时补到录制结束。
    pending: Option<(Vec<u8>, u64)>,
    finished: bool,
}

impl WebpEncoder {
    fn new(config: &RecordConfig, region: RecordRegion) -> Result<Self, RecordError> {
        let path = temp_path(RecordFormat::Webp);
        let writer = AnimatedWebpWriter::new(&path, region.width, region.height)?;
        Ok(Self {
            writer: Some(writer),
            path,
            width: region.width,
            height: region.height,
            quality: config.quality.clamp(1, 100),
            pending: None,
            finished: false,
        })
    }

    fn flush_pending(&mut self, duration_ms: u32) -> Result<(), RecordError> {
        let Some((rgb, _timestamp)) = self.pending.take() else {
            return Ok(());
        };
        self.writer
            .as_mut()
            .ok_or_else(|| encode_error("webp encoder already finished"))?
            .add_frame(&rgb, self.width, self.height, duration_ms, self.quality)
    }
}

impl FrameEncoder for WebpEncoder {
    fn push(&mut self, frame: &Frame, timestamp_ms: u64) -> Result<(), RecordError> {
        check_frame(frame, self.width, self.height)?;
        let rgb = frame_rgb(frame)?;
        let timestamp_ms = if self.pending.is_none() {
            0
        } else {
            timestamp_ms
        };
        if let Some((pending_rgb, pending_timestamp)) = self.pending.as_ref() {
            if *pending_rgb == rgb && timestamp_ms.saturating_sub(*pending_timestamp) < 0x0080_0000 {
                // 连续完全相同帧合并持续时间，不写入冗余 ANMF 帧。
                return Ok(());
            }
            let duration = timestamp_ms.saturating_sub(*pending_timestamp).max(1) as u32;
            self.flush_pending(duration)?;
        }
        self.pending = Some((rgb, timestamp_ms));
        Ok(())
    }

    fn finish(mut self: Box<Self>, end_ms: u64) -> Result<(), RecordError> {
        if let Some((_, start)) = self.pending.as_ref() {
            let duration = end_ms.saturating_sub(*start).max(1) as u32;
            self.flush_pending(duration)?;
        }
        if let Some(writer) = self.writer.take() {
            writer.finish()?;
        }
        self.finished = true;
        Ok(())
    }

    fn temp_path(&self) -> &Path {
        &self.path
    }
}

impl Drop for WebpEncoder {
    fn drop(&mut self) {
        self.writer = None;
        if !self.finished {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// WebP RIFF 容器最大字节数（4 字节文件头长度字段限制：`u32::MAX + 8`）。
const WEBP_MAX_RIFF_FILE_BYTES: u64 = u32::MAX as u64 + 8;

/// 校验 WebP RIFF 容器累计字节数是否溢出 4GB 上限（防止收尾回填截断损坏容器）。
pub fn check_webp_riff_bounds(
    current_bytes: u64,
    addition: u64,
) -> Result<u64, RecordError> {
    let next = current_bytes
        .checked_add(addition)
        .filter(|&total| total <= WEBP_MAX_RIFF_FILE_BYTES)
        .ok_or_else(|| encode_error("webp RIFF 4GB size limit exceeded"))?;
    Ok(next)
}

/// 动画 WebP 容器写出:RIFF/WEBP + VP8X/ANIM 头 + 每帧 ANMF。
/// 帧数据来自 `webp::Encoder` 逐帧编码的 VP8/VP8L 块；后续帧仅写出 2px 偶数对齐的
/// 帧间变化脏矩形（`flags = 0x02`：覆写子矩形、保留其余画布），显著压缩局部变化录屏体积。
struct AnimatedWebpWriter {
    file: BufWriter<File>,
    path: PathBuf,
    written_bytes: u64,
    /// 已写入容器的上一帧完整 RGB，用于计算最小偶数对齐脏矩形。
    last_rgb: Option<Vec<u8>>,
}

impl AnimatedWebpWriter {
    fn new(path: &Path, width: u32, height: u32) -> Result<Self, RecordError> {
        let mut header = Vec::with_capacity(30);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&0u32.to_le_bytes()); // 收尾时回填总长度
        header.extend_from_slice(b"WEBP");
        // VP8X:flags(animation) + 画布宽高(24 位,减一)。
        header.extend_from_slice(b"VP8X");
        header.extend_from_slice(&10u32.to_le_bytes());
        header.push(0x02);
        header.extend_from_slice(&[0, 0, 0]);
        write_u24(&mut header, width - 1);
        write_u24(&mut header, height - 1);
        // ANIM:背景色(透明黑)+ 无限循环。
        header.extend_from_slice(b"ANIM");
        header.extend_from_slice(&6u32.to_le_bytes());
        header.extend_from_slice(&[0, 0, 0, 0]);
        header.extend_from_slice(&0u16.to_le_bytes());
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        let mut file = BufWriter::new(file);
        file.write_all(&header)
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
            written_bytes: header.len() as u64,
            last_rgb: None,
        })
    }

    fn add_frame(
        &mut self,
        rgb: &[u8],
        width: u32,
        height: u32,
        duration_ms: u32,
        quality: u8,
    ) -> Result<(), RecordError> {
        let rect = match self.last_rgb.as_deref() {
            None => DirtyRect {
                x: 0,
                y: 0,
                width,
                height,
            },
            Some(prev) => match compute_dirty_rect(prev, rgb, width, height, true) {
                Some(dirty) => dirty,
                None => DirtyRect {
                    x: 0,
                    y: 0,
                    width: width.min(2),
                    height: height.min(2),
                },
            },
        };
        debug_assert_eq!(rect.x % 2, 0);
        debug_assert_eq!(rect.y % 2, 0);
        let is_full = rect.x == 0 && rect.y == 0 && rect.width == width && rect.height == height;
        let sub_buf;
        let encode_rgb: &[u8] = if is_full {
            rgb
        } else {
            sub_buf = extract_rgb_subrect(rgb, width, rect);
            &sub_buf
        };
        let memory = webp::Encoder::from_rgb(encode_rgb, rect.width, rect.height)
            .encode(f32::from(quality));
        let encoded: &[u8] = &memory;
        let (fourcc, payload) = webp_frame_chunk(encoded)?;
        let pad = payload.len() % 2;
        let payload_len = u32::try_from(payload.len())
            .map_err(|_| encode_error("webp frame payload exceeds 4GB"))?;
        let chunk_size = 16u32
            .checked_add(8)
            .and_then(|v| v.checked_add(payload_len))
            .and_then(|v| v.checked_add(pad as u32))
            .ok_or_else(|| encode_error("webp ANMF chunk overflow"))?;
        let frame_total_bytes = 8u64 + u64::from(chunk_size);
        let next_total = check_webp_riff_bounds(self.written_bytes, frame_total_bytes)?;
        let mut header = Vec::with_capacity(32);
        header.extend_from_slice(b"ANMF");
        header.extend_from_slice(&chunk_size.to_le_bytes());
        write_u24(&mut header, rect.x / 2); // 帧 X(单位 2px)
        write_u24(&mut header, rect.y / 2); // 帧 Y(单位 2px)
        write_u24(&mut header, rect.width - 1);
        write_u24(&mut header, rect.height - 1);
        write_u24(&mut header, duration_ms & 0x00FF_FFFF);
        header.push(0x02); // B=1(不混合、直接覆写子矩形)、D=0(不处置、保留其余画布)
        header.extend_from_slice(fourcc);
        header.extend_from_slice(&payload_len.to_le_bytes());
        self.file
            .write_all(&header)
            .and_then(|_| self.file.write_all(payload))
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        if pad == 1 {
            self.file
                .write_all(&[0])
                .map_err(|error| RecordError::TempIo(error.to_string()))?;
        }
        self.written_bytes = next_total;
        match self.last_rgb.as_mut() {
            Some(buf) => {
                buf.clear();
                buf.extend_from_slice(rgb);
            }
            None => self.last_rgb = Some(rgb.to_vec()),
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), RecordError> {
        self.file
            .flush()
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        let total = self
            .file
            .stream_position()
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        let riff_size = u32::try_from(total.saturating_sub(8))
            .map_err(|_| encode_error("webp RIFF 4GB size limit exceeded"))?;
        self.file
            .seek(SeekFrom::Start(4))
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        self.file
            .write_all(&riff_size.to_le_bytes())
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        self.file
            .flush()
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        log::info!(
            "record webp wrote bytes={total} path={}",
            self.path.display()
        );
        Ok(())
    }
}

/// 从单帧 WebP 文件里取出 VP8/VP8L FourCC 与码流块(去掉 RIFF 容器)。
fn webp_frame_chunk(bytes: &[u8]) -> Result<(&[u8; 4], &[u8]), RecordError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(encode_error("webp container malformed"));
    }
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let fourcc: &[u8; 4] = bytes[offset..offset + 4]
            .try_into()
            .map_err(|_| encode_error("webp chunk fourcc"))?;
        let size = u32::from_le_bytes(
            bytes[offset + 4..offset + 8]
                .try_into()
                .map_err(|_| encode_error("webp chunk size"))?,
        ) as usize;
        let start = offset + 8;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| encode_error("webp chunk truncated"))?;
        if fourcc == b"VP8 " || fourcc == b"VP8L" {
            return Ok((fourcc, &bytes[start..end]));
        }
        offset = end + (size % 2);
    }
    Err(encode_error("webp frame payload missing"))
}

fn write_u24(buffer: &mut Vec<u8>, value: u32) {
    let bytes = value.to_le_bytes();
    buffer.extend_from_slice(&bytes[0..3]);
}

// ---------------------------------------------------------------------------
// MP4(H.264)
// ---------------------------------------------------------------------------

/// 连续完全相同帧合并为单一样本时的最大时长上限（毫秒），兼顾静态画面降耗与拖动 seek 响应度。
const MP4_MAX_STATIC_MERGE_MS: u64 = 2_000;

struct PendingMp4 {
    bytes: Vec<u8>,
    is_sync: bool,
    timestamp_ms: u64,
}

struct Mp4Encoder {
    encoder: openh264::encoder::Encoder,
    writer: Option<mp4::Mp4Writer<BufWriter<File>>>,
    path: PathBuf,
    width: u16,
    height: u16,
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// 复用 I420 转换缓冲，避免 30fps 录制时每帧重复分配 3–12MB 临时缓冲。
    yuv: openh264::formats::YUVBuffer,
    /// 上一次实际送入编码器的 RGBA 帧，用于合并静止画面跳过冗余 RGBA→YUV 与 H.264 编码。
    last_rgba: Vec<u8>,
    /// 上一帧样本。持续时间用下一帧的录制时刻减去这一帧的时刻。
    pending: Option<PendingMp4>,
    finished: bool,
}

impl Mp4Encoder {
    fn new(config: &RecordConfig, region: RecordRegion) -> Result<Self, RecordError> {
        if region.width % 2 != 0 || region.height % 2 != 0 {
            return Err(RecordError::Region);
        }
        let width = region.width as u16;
        let height = region.height as u16;
        let fps = config.fps.max(1);
        let (qp_min, qp_max) = qp_range_for_quality(config.quality);
        let encoder_config = openh264::encoder::EncoderConfig::new()
            .max_frame_rate(openh264::encoder::FrameRate::from_hz(fps as f32))
            .usage_type(openh264::encoder::UsageType::ScreenContentRealTime)
            .rate_control_mode(openh264::encoder::RateControlMode::Quality)
            .qp(openh264::encoder::QpRange::new(qp_min, qp_max))
            // 录屏不能跳帧:跳帧会压缩录制时间轴。
            .skip_frames(false)
            // 屏幕内容模式下这两项本就会被编码器关闭,显式关掉避免告警噪声。
            .adaptive_quantization(false)
            .background_detection(false)
            .intra_frame_period(openh264::encoder::IntraFramePeriod::from_num_frames(
                fps.saturating_mul(5),
            ))
            // openh264 的 RGBA→I420 转换使用 BT.601 系数(limited range),
            // VUI 按实际转换矩阵标注,避免播放器按 BT.709 解读造成偏色。
            .vui(openh264::encoder::VuiConfig::bt601());
        let encoder = openh264::encoder::Encoder::with_api_config(
            openh264::OpenH264API::from_source(),
            encoder_config,
        )
        .map_err(|error| encode_error(error.to_string()))?;
        Ok(Self {
            encoder,
            writer: None,
            path: temp_path(RecordFormat::Mp4),
            width,
            height,
            sps: Vec::new(),
            pps: Vec::new(),
            yuv: openh264::formats::YUVBuffer::new(usize::from(width), usize::from(height)),
            last_rgba: Vec::new(),
            pending: None,
            finished: false,
        })
    }

    fn start_writer(&mut self) -> Result<(), RecordError> {
        if self.sps.is_empty() || self.pps.is_empty() {
            return Err(encode_error("h264 parameter sets missing"));
        }
        let file = match std::fs::File::create(&self.path) {
            Ok(file) => file,
            Err(error) => return Err(RecordError::TempIo(error.to_string())),
        };
        let avc = mp4::AvcConfig {
            width: self.width,
            height: self.height,
            seq_param_set: self.sps.clone(),
            pic_param_set: self.pps.clone(),
        };
        let mp4_config = mp4::Mp4Config {
            major_brand: str::parse("isom").map_err(|_| encode_error("mp4 brand"))?,
            minor_version: 512,
            compatible_brands: ["isom", "iso2", "avc1", "mp41"]
                .iter()
                .map(|brand| str::parse(brand).map_err(|_| encode_error("mp4 brand")))
                .collect::<Result<Vec<_>, _>>()?,
            // 时间刻度用毫秒,样本时长才能写成真实录制间隔,而不是恒定的 1/fps。
            timescale: 1000,
        };
        let mut writer = mp4::Mp4Writer::write_start(BufWriter::new(file), &mp4_config)
            .map_err(|error| encode_error(error.to_string()))?;
        writer
            .add_track(&mp4::TrackConfig {
                track_type: mp4::TrackType::Video,
                timescale: 1000,
                language: String::from("und"),
                media_conf: mp4::MediaConfig::AvcConfig(avc),
            })
            .map_err(|error| encode_error(error.to_string()))?;
        self.writer = Some(writer);
        Ok(())
    }

    fn write_pending(&mut self, next_timestamp_ms: u64) -> Result<(), RecordError> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        let duration = u32::try_from(
            next_timestamp_ms
                .saturating_sub(pending.timestamp_ms)
                .max(1),
        )
        .unwrap_or(u32::MAX);
        let sample = mp4::Mp4Sample {
            start_time: pending.timestamp_ms,
            duration,
            rendering_offset: 0,
            is_sync: pending.is_sync,
            bytes: pending.bytes.into(),
        };
        self.writer
            .as_mut()
            .ok_or_else(|| encode_error("mp4 writer missing"))?
            .write_sample(1, &sample)
            .map_err(|error| encode_error(error.to_string()))
    }
}

impl FrameEncoder for Mp4Encoder {
    fn push(&mut self, frame: &Frame, timestamp_ms: u64) -> Result<(), RecordError> {
        check_frame(frame, u32::from(self.width), u32::from(self.height))?;
        if let Some(pending) = &self.pending {
            if !self.last_rgba.is_empty()
                && frame.rgba == self.last_rgba
                && timestamp_ms.saturating_sub(pending.timestamp_ms) < MP4_MAX_STATIC_MERGE_MS
            {
                // 静止帧直接沿用待写样本，待后续帧变化或结束时以 VFR 真实时长写入。
                return Ok(());
            }
        }
        self.yuv.read_rgba8(openh264::formats::RgbaSliceU8::new(
            &frame.rgba,
            (usize::from(self.width), usize::from(self.height)),
        ));
        let (nals, frame_type) = {
            let bitstream = self
                .encoder
                .encode(&self.yuv)
                .map_err(|error| encode_error(error.to_string()))?;
            let mut nals: Vec<Vec<u8>> = Vec::new();
            for index in 0..bitstream.num_layers() {
                let Some(layer) = bitstream.layer(index) else {
                    continue;
                };
                // SPS/PPS 位于非视频层,不能按 `is_video` 过滤。
                for nal_index in 0..layer.nal_count() {
                    let Some(nal) = layer.nal_unit(nal_index) else {
                        continue;
                    };
                    // OpenH264 输出为 Annex B(带起始码),avcC 与样本需要裸 NAL。
                    let payload = strip_start_code(nal);
                    let nal_type = payload.first().map_or(0, |byte| byte & 0x1F);
                    if nal_type == 7 {
                        if self.sps.is_empty() {
                            self.sps = payload.to_vec();
                        }
                    } else if nal_type == 8 {
                        if self.pps.is_empty() {
                            self.pps = payload.to_vec();
                        }
                    } else {
                        nals.push(payload.to_vec());
                    }
                }
            }
            (nals, bitstream.frame_type())
        };
        if self.writer.is_none() {
            self.start_writer()?;
        }
        let timestamp_ms = if self.pending.is_none() {
            0
        } else {
            timestamp_ms
        };
        self.write_pending(timestamp_ms)?;
        let is_sync = matches!(
            frame_type,
            openh264::encoder::FrameType::IDR | openh264::encoder::FrameType::I
        );
        self.last_rgba.clear();
        self.last_rgba.extend_from_slice(&frame.rgba);
        self.pending = Some(PendingMp4 {
            bytes: avcc_sample(&nals),
            is_sync,
            timestamp_ms,
        });
        Ok(())
    }

    fn finish(mut self: Box<Self>, end_ms: u64) -> Result<(), RecordError> {
        if self.pending.is_none() {
            return Err(RecordError::Empty);
        }
        self.write_pending(end_ms.max(1))?;
        let Some(mut writer) = self.writer.take() else {
            return Err(RecordError::Empty);
        };
        writer
            .write_end()
            .map_err(|error| encode_error(error.to_string()))?;
        writer
            .into_writer()
            .flush()
            .map_err(|error| RecordError::TempIo(error.to_string()))?;
        self.finished = true;
        log::info!(
            "record mp4 wrote size={}x{} path={}",
            self.width,
            self.height,
            self.path.display()
        );
        Ok(())
    }

    fn temp_path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Mp4Encoder {
    fn drop(&mut self) {
        self.writer = None;
        if !self.finished {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// 去掉 Annex B 起始码(3 或 4 字节);没有起始码时原样返回。
fn strip_start_code(nal: &[u8]) -> &[u8] {
    if nal.len() >= 4 && nal[0] == 0 && nal[1] == 0 && nal[2] == 0 && nal[3] == 1 {
        return &nal[4..];
    }
    if nal.len() >= 3 && nal[0] == 0 && nal[1] == 0 && nal[2] == 1 {
        return &nal[3..];
    }
    nal
}

/// 每个 NAL 前置 4 字节长度成 AVCC 样本。
fn avcc_sample(nals: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = nals.iter().map(|nal| 4 + nal.len()).sum();
    let mut out = Vec::with_capacity(total);
    for nal in nals {
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cropmark_core::buffer::{accept_buffer, RawBuffer};

    fn solid_frame(w: u32, h: u32, rgba: [u8; 4]) -> Frame {
        let mut buf = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            buf.extend_from_slice(&rgba);
        }
        accept_buffer(RawBuffer::ready(w, h, buf)).expect("frame")
    }

    #[test]
    fn encoder_region_validation_and_qp_mapping() {
        assert!(validate_region(RecordFormat::Gif, RecordRegion::new(0, 0, 0, 10)).is_err());
        assert!(validate_region(RecordFormat::Webp, RecordRegion::new(0, 0, 16384, 10)).is_err());
        assert!(validate_region(RecordFormat::Mp4, RecordRegion::new(0, 0, 4000, 100)).is_err());
        assert!(validate_region(RecordFormat::Mp4, RecordRegion::new(0, 0, 3840, 2160)).is_ok());

        let (hi_min, hi_max) = qp_range_for_quality(90);
        let (mid_min, mid_max) = qp_range_for_quality(75);
        let (lo_min, lo_max) = qp_range_for_quality(55);
        assert!(hi_min < mid_min && mid_min < lo_min);
        assert!(hi_max < mid_max && mid_max < lo_max);
    }

    #[test]
    fn encoder_gif_streams_frames_and_writes_valid_header() {
        let config = RecordConfig { format: RecordFormat::Gif, fps: 10, ..RecordConfig::default() };
        let region = RecordRegion::new(0, 0, 16, 12);
        let mut enc = open(&config, region).expect("open gif");
        let path = enc.temp_path().to_path_buf();
        enc.push(&solid_frame(16, 12, [220, 40, 40, 255]), 0).expect("frame 0");
        enc.push(&solid_frame(16, 12, [40, 220, 40, 255]), 100).expect("frame 1");
        enc.finish(200).expect("finish gif");

        let bytes = std::fs::read(&path).expect("read gif");
        assert!(bytes.starts_with(b"GIF89a"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn encoder_webp_streams_animated_riff_chunks() {
        let config = RecordConfig { format: RecordFormat::Webp, fps: 10, ..RecordConfig::default() };
        let region = RecordRegion::new(0, 0, 16, 16);
        let mut enc = open(&config, region).expect("open webp");
        let path = enc.temp_path().to_path_buf();
        enc.push(&solid_frame(16, 16, [20, 100, 220, 255]), 0).expect("frame 0");
        enc.push(&solid_frame(16, 16, [220, 100, 20, 255]), 120).expect("frame 1");
        enc.finish(240).expect("finish webp");

        let bytes = std::fs::read(&path).expect("read webp");
        assert!(bytes.starts_with(b"RIFF"));
        assert_eq!(&bytes[8..12], b"WEBP");
        assert!(bytes.windows(4).any(|w| w == b"ANIM"));
        assert!(bytes.windows(4).any(|w| w == b"ANMF"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn encoder_mp4_h264_writes_playable_boxes_and_enforces_even_dims() {
        let config = RecordConfig { format: RecordFormat::Mp4, fps: 15, ..RecordConfig::default() };
        assert!(open(&config, RecordRegion::new(0, 0, 17, 16)).is_err());

        let region = RecordRegion::new(0, 0, 32, 24);
        let mut enc = open(&config, region).expect("open mp4");
        let path = enc.temp_path().to_path_buf();
        enc.push(&solid_frame(32, 24, [30, 180, 60, 255]), 0).expect("frame 0");
        enc.push(&solid_frame(32, 24, [180, 30, 60, 255]), 66).expect("frame 1");
        // Mismatched frame size must error cleanly
        assert!(enc.push(&solid_frame(16, 16, [0, 0, 0, 255]), 100).is_err());
        enc.finish(133).expect("finish mp4");

        let bytes = std::fs::read(&path).expect("read mp4");
        assert!(bytes.windows(4).any(|w| w == b"ftyp"));
        assert!(bytes.windows(4).any(|w| w == b"moov"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn encoder_temp_file_cleanup_on_drop_and_preserve_on_finish() {
        let config = RecordConfig { format: RecordFormat::Gif, fps: 10, ..RecordConfig::default() };
        let region = RecordRegion::new(0, 0, 8, 8);
        let dropped_path = {
            let enc = open(&config, region).expect("open");
            let p = enc.temp_path().to_path_buf();
            assert!(p.exists());
            p
        };
        assert!(!dropped_path.exists(), "unfinished encoder must delete temp file on Drop");
    }

    /// 构造拟真桌面背景（平滑渐变 + 规则卡片色块）+ 局部移动红色指示块的测试帧序列。
    fn localized_motion_frame(w: u32, h: u32, box_x: u32, box_y: u32, box_size: u32) -> Frame {
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let p = (y as usize * w as usize + x as usize) * 4;
                // 平滑渐变 + 规则 UI 卡片条纹（保证全帧编码具备真实桌面复杂度且无极端锯齿噪声）
                let card = ((x / 32) + (y / 24)) % 3;
                let base_r = 28u32 + (x * 100) / w.max(1);
                let base_g = 48u32 + (y * 110) / h.max(1);
                let base_b = 110u32 + ((x + y) * 70) / (w + h).max(1);
                let delta = match card {
                    0 => 0u32,
                    1 => 18,
                    _ => 34,
                };
                rgba[p] = (base_r + delta).min(235) as u8;
                rgba[p + 1] = (base_g + delta).min(235) as u8;
                rgba[p + 2] = (base_b + delta / 2).min(235) as u8;
                rgba[p + 3] = 255;
            }
        }
        for y in box_y..(box_y + box_size).min(h) {
            for x in box_x..(box_x + box_size).min(w) {
                let p = (y as usize * w as usize + x as usize) * 4;
                rgba[p] = 240;
                rgba[p + 1] = 36;
                rgba[p + 2] = 36;
                rgba[p + 3] = 255;
            }
        }
        accept_buffer(RawBuffer::ready(w, h, rgba)).expect("motion frame")
    }

    fn read_u24_le(bytes: &[u8]) -> u32 {
        u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
    }

    #[test]
    fn dirty_rect_handles_identical_odd_coords_and_even_alignment() {
        let f0 = localized_motion_frame(64, 48, 10, 10, 8);
        let rgb0 = frame_rgb(&f0).unwrap();
        assert_eq!(compute_dirty_rect(&rgb0, &rgb0, 64, 48, false), None);
        assert_eq!(compute_dirty_rect(&rgb0, &rgb0, 64, 48, true), None);

        // 单个奇数坐标像素变化 (15, 13)
        let mut rgb1 = rgb0.clone();
        let idx = (13 * 64 + 15) * 3;
        rgb1[idx] = rgb1[idx].wrapping_add(50);

        let exact = compute_dirty_rect(&rgb0, &rgb1, 64, 48, false).expect("dirty");
        assert_eq!(
            exact,
            DirtyRect {
                x: 15,
                y: 13,
                width: 1,
                height: 1
            }
        );

        let aligned = compute_dirty_rect(&rgb0, &rgb1, 64, 48, true).expect("aligned dirty");
        assert_eq!(aligned.x % 2, 0);
        assert_eq!(aligned.y % 2, 0);
        assert!(aligned.x <= 15 && aligned.x + aligned.width > 15);
        assert!(aligned.y <= 13 && aligned.y + aligned.height > 13);
        assert_eq!(aligned, DirtyRect { x: 14, y: 12, width: 2, height: 2 });
    }

    #[test]
    fn encoder_gif_differential_reduces_size_and_roundtrips_without_ghosting() {
        let (w, h) = (240u32, 160u32);
        let positions: [(u32, u32); 8] = [
            (21, 21),
            (37, 25),
            (53, 29),
            (69, 33),
            (85, 37),
            (101, 41),
            (117, 45),
            (133, 49),
        ];
        let frames: Vec<Frame> = positions
            .iter()
            .map(|&(x, y)| localized_motion_frame(w, h, x, y, 16))
            .collect();

        for quality in [90u8, 72u8, 50u8] {
            // 1) 差分编码
            let config = RecordConfig {
                format: RecordFormat::Gif,
                fps: 10,
                quality,
                ..RecordConfig::default()
            };
            let region = RecordRegion::new(0, 0, w, h);
            let mut enc = open(&config, region).expect("open diff gif");
            let diff_path = enc.temp_path().to_path_buf();
            for (i, frame) in frames.iter().enumerate() {
                enc.push(frame, (i as u64) * 100).expect("push");
            }
            enc.finish(frames.len() as u64 * 100).expect("finish");
            let diff_bytes = std::fs::read(&diff_path).expect("read diff gif");
            let _ = std::fs::remove_file(&diff_path);

            // 2) 对照：全帧 GIF 编码基线（每帧均整幅编码）
            let mut full_bytes = Vec::new();
            {
                let mut full_enc =
                    gif::Encoder::new(&mut full_bytes, w as u16, h as u16, &[]).expect("full enc");
                full_enc.set_repeat(gif::Repeat::Infinite).unwrap();
                let mode = GifQualityMode::from_quality(quality);
                for frame in &frames {
                    let rgb = frame_rgb(frame).unwrap();
                    let mut gf = match mode {
                        GifQualityMode::High => {
                            gif::Frame::from_rgb_speed(w as u16, h as u16, &rgb, GIF_SPEED)
                        }
                        GifQualityMode::Medium | GifQualityMode::Low => {
                            let (indices, palette, _) =
                                quantize_rgb_median_cut_masked(&rgb, None, mode);
                            gif::Frame::from_palette_pixels(
                                w as u16,
                                h as u16,
                                indices,
                                palette,
                                None,
                            )
                        }
                    };
                    gf.delay = 10;
                    full_enc.write_frame(&gf).unwrap();
                }
            }
            assert!(
                diff_bytes.len() < full_bytes.len() / 2,
                "quality={quality}: differential gif ({}B) should be < 50% of full-frame ({}B)",
                diff_bytes.len(),
                full_bytes.len()
            );

            // 3) 用 gif 解码器逐帧合成，验证零残影且旧位置完整恢复背景
            let mut decode_opts = gif::DecodeOptions::new();
            decode_opts.set_color_output(gif::ColorOutput::RGBA);
            let mut decoder = decode_opts
                .read_info(std::io::Cursor::new(&diff_bytes))
                .expect("decode gif");
            let mut canvas = vec![0u8; (w * h * 4) as usize];
            let mut decoded_count = 0usize;
            while let Some(gf) = decoder.read_next_frame().expect("read frame") {
                assert_eq!(gf.dispose, gif::DisposalMethod::Keep);
                if decoded_count > 0 {
                    assert!(
                        u32::from(gf.width) < w && u32::from(gf.height) < h,
                        "subsequent frame should be cropped to dirty rect"
                    );
                }
                for row in 0..usize::from(gf.height) {
                    for col in 0..usize::from(gf.width) {
                        let s = (row * usize::from(gf.width) + col) * 4;
                        if gf.buffer[s + 3] == 0 {
                            continue;
                        }
                        let dst_x = usize::from(gf.left) + col;
                        let dst_y = usize::from(gf.top) + row;
                        let d = (dst_y * w as usize + dst_x) * 4;
                        canvas[d..d + 4].copy_from_slice(&gf.buffer[s..s + 4]);
                    }
                }
                // 校验当前红块中心显著偏红（Low 档仅 20 色覆盖整幅首帧，放宽首帧色差；后续差分块或中/高档严格校验）
                let (bx, by) = positions[decoded_count];
                let center = ((by + 8) as usize * w as usize + (bx + 8) as usize) * 4;
                if quality >= 65 || decoded_count > 0 {
                    assert!(
                        canvas[center] > 180 && canvas[center + 1] < 90 && canvas[center + 2] < 90,
                        "quality={quality} frame={decoded_count}: active box color wrong: {:?}",
                        &canvas[center..center + 4]
                    );
                } else {
                    assert!(
                        canvas[center] > canvas[center + 1].saturating_add(40)
                            && canvas[center] > canvas[center + 2].saturating_add(20),
                        "quality={quality} frame=0: active box should stay reddish: {:?}",
                        &canvas[center..center + 4]
                    );
                }
                // 校验上一帧红块旧位置已还原为背景（无红色残影）
                if decoded_count > 0 {
                    let (px, py) = positions[decoded_count - 1];
                    let old_p = ((py + 2) as usize * w as usize + (px + 2) as usize) * 4;
                    let expected = &frames[decoded_count].rgba[old_p..old_p + 3];
                    let got = &canvas[old_p..old_p + 3];
                    let max_err = expected[0]
                        .abs_diff(got[0])
                        .max(expected[1].abs_diff(got[1]))
                        .max(expected[2].abs_diff(got[2]));
                    assert!(
                        max_err <= 48,
                        "quality={quality} frame={decoded_count}: ghosting at old pos ({px},{py}): expected={expected:?}, got={got:?}"
                    );
                }
                decoded_count += 1;
            }
            assert_eq!(decoded_count, frames.len());
        }
    }

    #[test]
    fn encoder_webp_differential_anmf_even_aligned_reduces_size_and_reconstructs_cleanly() {
        let (w, h) = (240u32, 160u32);
        // 刻意采用奇数起始坐标验证 ANMF 2px 偶数对齐
        let positions: [(u32, u32); 8] = [
            (21, 21),
            (37, 25),
            (53, 29),
            (69, 33),
            (85, 37),
            (101, 41),
            (117, 45),
            (133, 49),
        ];
        let frames: Vec<Frame> = positions
            .iter()
            .map(|&(x, y)| localized_motion_frame(w, h, x, y, 16))
            .collect();

        let config = RecordConfig {
            format: RecordFormat::Webp,
            fps: 10,
            quality: 80,
            ..RecordConfig::default()
        };
        let region = RecordRegion::new(0, 0, w, h);
        let mut enc = open(&config, region).expect("open diff webp");
        let path = enc.temp_path().to_path_buf();
        for (i, frame) in frames.iter().enumerate() {
            enc.push(frame, (i as u64) * 100).expect("push");
        }
        enc.finish(frames.len() as u64 * 100).expect("finish");
        let bytes = std::fs::read(&path).expect("read webp");
        let _ = std::fs::remove_file(&path);

        // 全帧 VP8 编码体积基线
        let full_total: usize = frames
            .iter()
            .map(|f| {
                let rgb = frame_rgb(f).unwrap();
                let mem = webp::Encoder::from_rgb(&rgb, w, h).encode(80.0);
                mem.len()
            })
            .sum();
        assert!(
            bytes.len() < full_total / 2,
            "differential webp ({}B) should be < 50% of full-frame baseline ({}B)",
            bytes.len(),
            full_total
        );

        // 严格解析 RIFF / VP8X / ANIM / ANMF 并用 webp::Decoder 逐子块解码复原画布
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WEBP");
        let riff_len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        assert_eq!(riff_len + 8, bytes.len());

        let mut offset = 12usize;
        let mut saw_vp8x = false;
        let mut saw_anim = false;
        let mut canvas = vec![0u8; (w * h * 3) as usize];
        let mut frame_idx = 0usize;

        while offset + 8 <= bytes.len() {
            let fourcc = &bytes[offset..offset + 4];
            let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
            let chunk = &bytes[offset + 8..offset + 8 + size];
            match fourcc {
                b"VP8X" => {
                    saw_vp8x = true;
                    assert_eq!(size, 10);
                    assert_eq!(chunk[0] & 0x02, 0x02);
                    assert_eq!(read_u24_le(&chunk[4..7]) + 1, w);
                    assert_eq!(read_u24_le(&chunk[7..10]) + 1, h);
                }
                b"ANIM" => {
                    saw_anim = true;
                    assert_eq!(size, 6);
                }
                b"ANMF" => {
                    assert!(size >= 24);
                    let fx = read_u24_le(&chunk[0..3]) * 2;
                    let fy = read_u24_le(&chunk[3..6]) * 2;
                    let fw = read_u24_le(&chunk[6..9]) + 1;
                    let fh = read_u24_le(&chunk[9..12]) + 1;
                    let duration = read_u24_le(&chunk[12..15]);
                    let flags = chunk[15];
                    assert_eq!(fx % 2, 0);
                    assert_eq!(fy % 2, 0);
                    assert!(fx + fw <= w && fy + fh <= h);
                    assert_eq!(duration, 100);
                    assert_eq!(flags, 0x02);
                    if frame_idx > 0 {
                        assert!(
                            fw < w && fh < h,
                            "frame {frame_idx} ANMF should be cropped: {fw}x{fh}"
                        );
                    }
                    let sub_fourcc = &chunk[16..20];
                    assert!(sub_fourcc == b"VP8 " || sub_fourcc == b"VP8L");
                    let sub_size =
                        u32::from_le_bytes(chunk[20..24].try_into().unwrap()) as usize;
                    let sub_payload = &chunk[24..24 + sub_size];

                    // 封装为单帧 WebP 解码子矩形并按 flags=0x02 覆写到画布验证无残影
                    let pad = sub_payload.len() % 2;
                    let single_riff_len = (4 + 8 + sub_payload.len() + pad) as u32;
                    let mut single_webp = Vec::with_capacity(8 + single_riff_len as usize);
                    single_webp.extend_from_slice(b"RIFF");
                    single_webp.extend_from_slice(&single_riff_len.to_le_bytes());
                    single_webp.extend_from_slice(b"WEBP");
                    single_webp.extend_from_slice(sub_fourcc);
                    single_webp.extend_from_slice(&(sub_payload.len() as u32).to_le_bytes());
                    single_webp.extend_from_slice(sub_payload);
                    if pad == 1 {
                        single_webp.push(0);
                    }
                    let decoded = webp::Decoder::new(&single_webp)
                        .decode()
                        .expect("decode ANMF sub-frame");
                    assert_eq!(decoded.width(), fw);
                    assert_eq!(decoded.height(), fh);
                    let sub_pixels: &[u8] = &decoded;
                    let sub_bpp = if decoded.is_alpha() { 4 } else { 3 };
                    for row in 0..fh as usize {
                        for col in 0..fw as usize {
                            let s = (row * fw as usize + col) * sub_bpp;
                            let d = ((fy as usize + row) * w as usize + (fx as usize + col)) * 3;
                            canvas[d] = sub_pixels[s];
                            canvas[d + 1] = sub_pixels[s + 1];
                            canvas[d + 2] = sub_pixels[s + 2];
                        }
                    }

                    // 验证当前红块已渲染且旧位置已还原无残影
                    let (bx, by) = positions[frame_idx];
                    let center = ((by + 8) as usize * w as usize + (bx + 8) as usize) * 3;
                    assert!(
                        canvas[center] > 180
                            && canvas[center + 1] < 90
                            && canvas[center + 2] < 90,
                        "webp frame={frame_idx}: active box color wrong: {:?}",
                        &canvas[center..center + 3]
                    );
                    if frame_idx > 0 {
                        let (px, py) = positions[frame_idx - 1];
                        let old_p = ((py + 2) as usize * w as usize + (px + 2) as usize) * 3;
                        let exp_p = ((py + 2) as usize * w as usize + (px + 2) as usize) * 4;
                        let expected = &frames[frame_idx].rgba[exp_p..exp_p + 3];
                        let got = &canvas[old_p..old_p + 3];
                        let max_err = expected[0]
                            .abs_diff(got[0])
                            .max(expected[1].abs_diff(got[1]))
                            .max(expected[2].abs_diff(got[2]));
                        assert!(
                            max_err <= 42,
                            "webp frame={frame_idx}: ghosting at old pos ({px},{py}): expected={expected:?}, got={got:?}"
                        );
                    }
                    frame_idx += 1;
                }
                _ => {}
            }
            offset += 8 + size + (size % 2);
        }
        assert!(saw_vp8x && saw_anim);
        assert_eq!(frame_idx, frames.len());
    }

    #[test]
    fn encoder_coalesces_identical_consecutive_frames_in_gif_and_webp() {
        let (w, h) = (64u32, 48u32);
        let f0 = localized_motion_frame(w, h, 8, 8, 12);
        let f1 = localized_motion_frame(w, h, 32, 20, 12);

        // GIF: 4 consecutive identical f0 frames + 1 f1 frame -> only 2 encoded GIF frames
        let gif_cfg = RecordConfig {
            format: RecordFormat::Gif,
            fps: 10,
            quality: 80,
            ..RecordConfig::default()
        };
        let mut g = open(&gif_cfg, RecordRegion::new(0, 0, w, h)).expect("open gif");
        let g_path = g.temp_path().to_path_buf();
        g.push(&f0, 0).unwrap();
        g.push(&f0, 100).unwrap();
        g.push(&f0, 200).unwrap();
        g.push(&f0, 300).unwrap();
        g.push(&f1, 400).unwrap();
        g.finish(500).unwrap();
        let g_bytes = std::fs::read(&g_path).unwrap();
        let _ = std::fs::remove_file(&g_path);

        let mut dec = gif::DecodeOptions::new()
            .read_info(std::io::Cursor::new(&g_bytes))
            .unwrap();
        let mut delays = Vec::new();
        while let Some(fr) = dec.read_next_frame().unwrap() {
            delays.push(fr.delay);
        }
        assert_eq!(delays, vec![40, 10]);

        // WebP: same sequence -> only 2 ANMF frames with durations 400ms and 100ms
        let webp_cfg = RecordConfig {
            format: RecordFormat::Webp,
            fps: 10,
            quality: 80,
            ..RecordConfig::default()
        };
        let mut we = open(&webp_cfg, RecordRegion::new(0, 0, w, h)).expect("open webp");
        let w_path = we.temp_path().to_path_buf();
        we.push(&f0, 0).unwrap();
        we.push(&f0, 100).unwrap();
        we.push(&f0, 200).unwrap();
        we.push(&f0, 300).unwrap();
        we.push(&f1, 400).unwrap();
        we.finish(500).unwrap();
        let w_bytes = std::fs::read(&w_path).unwrap();
        let _ = std::fs::remove_file(&w_path);

        let mut durations = Vec::new();
        let mut off = 12usize;
        while off + 8 <= w_bytes.len() {
            let fourcc = &w_bytes[off..off + 4];
            let size = u32::from_le_bytes(w_bytes[off + 4..off + 8].try_into().unwrap()) as usize;
            if fourcc == b"ANMF" {
                durations.push(read_u24_le(&w_bytes[off + 8 + 12..off + 8 + 15]));
            }
            off += 8 + size + (size % 2);
        }
        assert_eq!(durations, vec![400, 100]);

        // MP4: identical consecutive frames coalesce into a single encoded sample with combined VFR duration
        let mp4_cfg = RecordConfig {
            format: RecordFormat::Mp4,
            fps: 10,
            quality: 80,
            ..RecordConfig::default()
        };
        let mut me = open(&mp4_cfg, RecordRegion::new(0, 0, w, h)).expect("open mp4");
        let m_path = me.temp_path().to_path_buf();
        me.push(&f0, 0).unwrap();
        me.push(&f0, 100).unwrap();
        me.push(&f0, 200).unwrap();
        me.push(&f0, 300).unwrap();
        me.push(&f1, 400).unwrap();
        me.finish(500).unwrap();
        let m_file = std::fs::File::open(&m_path).unwrap();
        let m_len = m_file.metadata().unwrap().len();
        let reader = mp4::Mp4Reader::read_header(std::io::BufReader::new(m_file), m_len).unwrap();
        let track = reader.tracks().values().next().unwrap();
        assert_eq!(track.sample_count(), 2);
        assert_eq!(track.duration().as_millis(), 500);
        let _ = std::fs::remove_file(&m_path);
    }

    #[test]
    fn encoder_gif_high_quality_diff_preserves_black_block_with_few_unchanged_pixels() {
        // 回归测试：默认高画质档（quality >= 80）从白底切到包含 >256 色渐变、大面积纯黑块
        // 及极少（1/4/16 个）未变像素的帧时，黑块绝不能被误映射为透明索引导致白底残影。
        let cases: &[(u32, u32, u32, usize, u8)] = &[
            (400, 300, 100, 1, 90),
            (400, 300, 100, 4, 80),
            (128, 128, 40, 4, 90),
            (128, 128, 40, 16, 80),
            (128, 128, 40, 4, 72),
            (128, 128, 40, 4, 50),
        ];

        for &(w, h, black_side, unchanged_count, quality) in cases {
            let white = [250u8, 250, 250, 255];
            let frame0 = solid_frame(w, h, white);

            let mut rgba1 = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                for x in 0..w {
                    let p = (y as usize * w as usize + x as usize) * 4;
                    // >256 色平滑三维色块渐变，确保超出单调色板上限
                    let r = ((x * 255) / w.max(1)) as u8;
                    let g = ((y * 255) / h.max(1)) as u8;
                    let b = (((x + y) * 255) / (w + h).max(1)) as u8;
                    // 避开与白底完全撞色，精确控制未变像素数量
                    rgba1[p] = r.min(240);
                    rgba1[p + 1] = g.min(240);
                    rgba1[p + 2] = b.min(240);
                    rgba1[p + 3] = 255;
                }
            }
            // 左上区域放置纯黑 [0,0,0] 方块
            let bx0 = 12u32;
            let by0 = 12u32;
            for y in by0..(by0 + black_side) {
                for x in bx0..(bx0 + black_side) {
                    let p = (y as usize * w as usize + x as usize) * 4;
                    rgba1[p..p + 4].copy_from_slice(&[0, 0, 0, 255]);
                }
            }
            // 在右下角保留极少量未变像素，强制触发 has_unchanged == true 且脏矩形覆盖整帧
            let mut unchanged_coords = Vec::with_capacity(unchanged_count);
            for i in 0..unchanged_count {
                let ux = w - 2 - (i as u32 % 8);
                let uy = h - 2 - (i as u32 / 8);
                let p = (uy as usize * w as usize + ux as usize) * 4;
                rgba1[p..p + 4].copy_from_slice(&white);
                unchanged_coords.push((ux, uy));
            }
            let frame1 = accept_buffer(RawBuffer::ready(w, h, rgba1)).expect("frame1");

            let config = RecordConfig {
                format: RecordFormat::Gif,
                fps: 10,
                quality,
                ..RecordConfig::default()
            };
            let mut enc = open(&config, RecordRegion::new(0, 0, w, h)).expect("open gif");
            let path = enc.temp_path().to_path_buf();
            enc.push(&frame0, 0).expect("push 0");
            enc.push(&frame1, 100).expect("push 1");
            enc.finish(200).expect("finish");
            let bytes = std::fs::read(&path).expect("read gif");
            let _ = std::fs::remove_file(&path);

            let mut decode_opts = gif::DecodeOptions::new();
            decode_opts.set_color_output(gif::ColorOutput::RGBA);
            let mut decoder = decode_opts
                .read_info(std::io::Cursor::new(&bytes))
                .expect("decode gif");
            let mut canvas = vec![0u8; (w * h * 4) as usize];
            let mut frames_decoded = 0usize;
            while let Some(gf) = decoder.read_next_frame().expect("read frame") {
                for row in 0..usize::from(gf.height) {
                    for col in 0..usize::from(gf.width) {
                        let s = (row * usize::from(gf.width) + col) * 4;
                        if gf.buffer[s + 3] == 0 {
                            continue;
                        }
                        let dst_x = usize::from(gf.left) + col;
                        let dst_y = usize::from(gf.top) + row;
                        let d = (dst_y * w as usize + dst_x) * 4;
                        canvas[d..d + 4].copy_from_slice(&gf.buffer[s..s + 4]);
                    }
                }
                frames_decoded += 1;
            }
            assert_eq!(frames_decoded, 2);

            // 验证深色块所有像素均完整覆盖上一帧白底，零透明残影
            let max_allowed = if quality >= 80 {
                16u8
            } else if quality >= 65 {
                32u8
            } else {
                48u8
            };
            let mut ghost_pixels = 0usize;
            for y in by0..(by0 + black_side) {
                for x in bx0..(bx0 + black_side) {
                    let p = (y as usize * w as usize + x as usize) * 4;
                    if canvas[p] > max_allowed
                        || canvas[p + 1] > max_allowed
                        || canvas[p + 2] > max_allowed
                    {
                        ghost_pixels += 1;
                    }
                }
            }
            assert_eq!(
                ghost_pixels, 0,
                "case {w}x{h} black={black_side} unchanged={unchanged_count} quality={quality}: \
                 found {ghost_pixels} ghosted dark pixels (sample={:?})",
                &canvas[((by0 as usize) * w as usize + bx0 as usize) * 4
                    ..((by0 as usize) * w as usize + bx0 as usize) * 4 + 4]
            );

            // 验证未变像素确实复用了上一帧白底
            for (ux, uy) in unchanged_coords {
                let p = (uy as usize * w as usize + ux as usize) * 4;
                assert!(
                    canvas[p] >= 240 && canvas[p + 1] >= 240 && canvas[p + 2] >= 240,
                    "unchanged pixel ({ux},{uy}) should stay white, got {:?}",
                    &canvas[p..p + 4]
                );
            }
        }
    }
}
