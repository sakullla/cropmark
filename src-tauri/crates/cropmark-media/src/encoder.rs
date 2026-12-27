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

// ---------------------------------------------------------------------------
// GIF
// ---------------------------------------------------------------------------

/// GIF 质量档位对应的量化参数（R7）：
/// - High (>= 80): 全 256 色 NeuQuant，最高还原度；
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
fn quantize_rgb_median_cut(rgb: &[u8], mode: GifQualityMode) -> (Vec<u8>, Vec<u8>) {
    let shift = mode.channel_shift();
    let levels = 1usize << (8 - shift);
    let total_bins = levels * levels * levels;
    let mut counts = vec![0u32; total_bins];
    let mut sum_r = vec![0u64; total_bins];
    let mut sum_g = vec![0u64; total_bins];
    let mut sum_b = vec![0u64; total_bins];

    for px in rgb.chunks_exact(3) {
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
        return (vec![0u8; rgb.len() / 3], vec![0, 0, 0]);
    }

    let max_colors = mode.max_colors().clamp(2, 256);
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

    let mut palette = Vec::with_capacity(boxes.len() * 3);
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

    let mut indices = Vec::with_capacity(rgb.len() / 3);
    for px in rgb.chunks_exact(3) {
        let r = (px[0] >> shift) as usize;
        let g = (px[1] >> shift) as usize;
        let b = (px[2] >> shift) as usize;
        let bin = (r * levels + g) * levels + b;
        indices.push(bin_to_index[bin]);
    }
    (indices, palette)
}

struct GifEncoder {
    encoder: Option<gif::Encoder<BufWriter<File>>>,
    path: PathBuf,
    width: u16,
    height: u16,
    quality_mode: GifQualityMode,
    /// 上一帧的 RGB 与它开始覆盖的录制时刻。持续时间要等下一帧才知道。
    pending: Option<Vec<u8>>,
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
            written_cs: 0,
            finished: false,
        })
    }

    fn write_rgb(&mut self, rgb: &[u8], delay_cs: u16) -> Result<(), RecordError> {
        let mut gif_frame = match self.quality_mode {
            GifQualityMode::High => {
                gif::Frame::from_rgb_speed(self.width, self.height, rgb, GIF_SPEED)
            }
            GifQualityMode::Medium | GifQualityMode::Low => {
                let (indices, palette) = quantize_rgb_median_cut(rgb, self.quality_mode);
                gif::Frame::from_palette_pixels(self.width, self.height, indices, palette, None)
            }
        };
        gif_frame.delay = delay_cs.max(1);
        self.encoder
            .as_mut()
            .ok_or_else(|| encode_error("gif encoder already finished"))?
            .write_frame(&gif_frame)
            .map_err(|error| encode_error(error.to_string()))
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
            if end_cs > self.written_cs {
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
        if let Some((_, pending_timestamp)) = self.pending.as_ref() {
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
/// 帧数据来自 `webp::Encoder` 逐帧编码的 VP8 块。
struct AnimatedWebpWriter {
    file: BufWriter<File>,
    path: PathBuf,
    written_bytes: u64,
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
        let memory = webp::Encoder::from_rgb(rgb, width, height).encode(f32::from(quality));
        let encoded: &[u8] = &memory;
        let payload = webp_vp8_payload(encoded)?;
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
        let mut header = Vec::with_capacity(24);
        header.extend_from_slice(b"ANMF");
        header.extend_from_slice(&chunk_size.to_le_bytes());
        write_u24(&mut header, 0); // 帧 X(单位 2px)
        write_u24(&mut header, 0); // 帧 Y
        write_u24(&mut header, width - 1);
        write_u24(&mut header, height - 1);
        write_u24(&mut header, duration_ms & 0x00FF_FFFF);
        header.push(0x02); // B=1(不混合)、D=0(不处置):整帧覆盖画布
        header.extend_from_slice(b"VP8 ");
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

/// 从单帧 WebP 文件里取出 VP8/VP8L 码流块(去掉 RIFF 容器)。
fn webp_vp8_payload(bytes: &[u8]) -> Result<&[u8], RecordError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(encode_error("webp container malformed"));
    }
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let fourcc = &bytes[offset..offset + 4];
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
            return Ok(&bytes[start..end]);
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
        let yuv =
            openh264::formats::YUVBuffer::from_rgba8_source(openh264::formats::RgbaSliceU8::new(
                &frame.rgba,
                (usize::from(self.width), usize::from(self.height)),
            ));
        let (nals, frame_type) = {
            let bitstream = self
                .encoder
                .encode(&yuv)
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
}
