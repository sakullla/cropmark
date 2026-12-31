//! R10/ADR-7：录制预览的纯 Rust 解码与播放。
//!
//! 录制停止后的预览不再依赖 WebView `<video>`：GIF 用 `gif` 解码，动画 WebP
//! 用纯 Rust `image-webp`（有损 VP8 + 无损 VP8L + 动画帧），MP4 用 `mp4`
//! 解复用后交给构建期随包的 `openh264` 解码。播放按需解码当前帧，不把整段
//! 录制展开进内存；进度与时长只依赖容器头部与帧时间轴。
//!
//! 视图层（`ui::record`）把 [`VideoView`] 的当前帧上传为 egui 纹理；本模块的
//! [`VideoPlayback`] 不依赖窗口系统，便于用真实编码产物做无头测试。

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use egui::{CornerRadius, CursorIcon, FontId, Frame as EguiFrame, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use image_webp::WebPDecoder;
use openh264::formats::YUVSource;

use crate::capture::buffer::Frame;
use crate::i18n;
use crate::record::{estimate_export_bytes, ExportScale, RecordExportOptions, RecordFormat};
use crate::settings::ExportQuality;

use super::design;
use super::theme::Palette;

#[cfg(test)]
mod tests;

/// 预览解码失败。`message` 生成当前语言的用户可读文案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoError {
    /// 扩展名/文件头不是支持的格式。
    Unsupported(String),
    /// 打开或读取容器失败。
    Open(String),
    /// 解码某一帧失败。
    Decode(String),
}

impl VideoError {
    pub fn message(&self) -> String {
        let detail = match self {
            Self::Unsupported(detail) | Self::Open(detail) | Self::Decode(detail) => detail.trim(),
        };
        let base = i18n::t("record.preview.failed");
        if detail.is_empty() {
            base
        } else {
            format!("{base} ({detail})")
        }
    }

    fn open(error: impl std::fmt::Display) -> Self {
        Self::Open(error.to_string())
    }

    fn decode(error: impl std::fmt::Display) -> Self {
        Self::Decode(error.to_string())
    }
}

/// 预览文件格式；与录制输出格式一致，不额外猜扩展名以外的内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoFormat {
    Gif,
    Webp,
    Mp4,
}

impl VideoFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        match path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("gif") => Some(Self::Gif),
            Some("webp") => Some(Self::Webp),
            Some("mp4") => Some(Self::Mp4),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gif => "GIF",
            Self::Webp => "WebP",
            Self::Mp4 => "MP4",
        }
    }
}

/// 按文件打开一帧序列。每种格式只在解码当前帧时占用一份 RGBA，
/// 并维护基于真实容器时间轴（GIF 帧延迟 / WebP ANMF / MP4 stts）的 VFR 帧起止表。
pub struct VideoClip {
    format: VideoFormat,
    path: PathBuf,
    width: u32,
    height: u32,
    frame_count: usize,
    duration_ms: u64,
    frame_starts: Vec<u64>,
    frame_durations: Vec<u64>,
    first_frame: Option<Frame>,
    source: Source,
}

#[allow(clippy::large_enum_variant)]
enum Source {
    Gif(GifSource),
    Webp(WebpSource),
    Mp4(Mp4Source),
}

struct GifSource {
    decoder: Option<gif::Decoder<BufReader<File>>>,
    canvas: Vec<u8>,
    /// 下一帧的序号；用于顺序播放和回退时重建解码器。
    next: usize,
    /// `DisposalMethod::Previous` 需要恢复的上一帧画布。
    previous: Option<Vec<u8>>,
}

struct WebpSource {
    decoder: Option<WebPDecoder<BufReader<File>>>,
    animated: bool,
    next: usize,
}

struct Mp4Source {
    reader: mp4::Mp4Reader<BufReader<File>>,
    track_id: u32,
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// 0-based 升序同步帧（IDR）索引表；`all_sync` 为真时表示容器未写 stss，每帧均为关键帧。
    sync_frames: Vec<usize>,
    all_sync: bool,
    decoder: Option<openh264::decoder::Decoder>,
    next: usize,
    /// 解码器输出可能滞后于输入样本；顺序播放时保留最近解出的画面。
    last: Option<Frame>,
}

impl VideoClip {
    pub fn open(path: &Path) -> Result<Self, VideoError> {
        let format = VideoFormat::from_path(path)
            .ok_or_else(|| VideoError::Unsupported(path.to_string_lossy().into_owned()))?;
        match format {
            VideoFormat::Gif => Self::open_gif(path),
            VideoFormat::Webp => Self::open_webp(path),
            VideoFormat::Mp4 => Self::open_mp4(path),
        }
    }

    pub fn format(&self) -> VideoFormat {
        self.format
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn frame_count(&self) -> usize {
        self.frame_count.max(1)
    }

    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// 第 `index` 帧的起点（毫秒）。GIF/WebP/MP4 均按真实 VFR 帧时长累计。
    pub fn frame_start_ms(&self, index: usize) -> u64 {
        if let Some(&start) = self.frame_starts.get(index) {
            return start;
        }
        let count = self.frame_count() as u64;
        let per = (self.duration_ms / count.max(1)).max(1);
        per * index as u64
    }

    /// 第 `index` 帧的显示时长（毫秒）。
    pub fn frame_duration_ms(&self, index: usize) -> u64 {
        if let Some(&dur) = self.frame_durations.get(index) {
            return dur;
        }
        let count = self.frame_count() as u64;
        (self.duration_ms / count.max(1)).max(1)
    }

    /// 时间轴位置对应的帧序号（真实 VFR 二分定位）。
    pub fn index_at(&self, position_ms: u64) -> usize {
        if self.frame_count() <= 1 {
            return 0;
        }
        if !self.frame_starts.is_empty() {
            let index = self
                .frame_starts
                .partition_point(|start| *start <= position_ms)
                .saturating_sub(1);
            return index.min(self.frame_starts.len().saturating_sub(1));
        }
        let count = self.frame_count() as u64;
        let per = (self.duration_ms / count.max(1)).max(1);
        ((position_ms / per) as usize).min(self.frame_count() - 1)
    }

    /// 解码第 `index` 帧。顺序播放只前进；回退/跳转对 MP4 按最近 IDR 关键帧快速定位。
    pub fn frame(&mut self, index: usize) -> Result<Frame, VideoError> {
        let index = index.min(self.frame_count().saturating_sub(1));
        match &mut self.source {
            Source::Gif(source) => {
                source.frame(self.path.as_path(), self.width, self.height, index)
            }
            Source::Webp(source) => {
                source.frame(self.path.as_path(), self.width, self.height, index)
            }
            Source::Mp4(source) => source.frame(index),
        }
    }

    fn meta(&self) -> ClipMeta {
        ClipMeta {
            format: self.format,
            width: self.width,
            height: self.height,
            frame_count: self.frame_count(),
            duration_ms: self.duration_ms,
            frame_starts: self.frame_starts.clone(),
            frame_durations: self.frame_durations.clone(),
        }
    }

    fn take_first_frame(&mut self) -> Option<Frame> {
        self.first_frame.take()
    }

    fn open_gif(path: &Path) -> Result<Self, VideoError> {
        let (width, height, delays) = scan_gif(path)?;
        let frame_durations: Vec<u64> = delays.iter().map(|&d| u64::from(d)).collect();
        let (frame_starts, duration_ms) = build_timeline(&frame_durations);
        let mut source = GifSource {
            decoder: None,
            canvas: vec![0; width as usize * height as usize * 4],
            next: 0,
            previous: None,
        };
        // 打开时先解首帧，既验证像素流可读，也避免第一帧空白。
        let first = source.frame(path, width, height, 0)?;
        Ok(Self {
            format: VideoFormat::Gif,
            path: path.to_path_buf(),
            width: first.width,
            height: first.height,
            frame_count: frame_durations.len().max(1),
            duration_ms: duration_ms.max(1),
            frame_starts,
            frame_durations,
            first_frame: Some(first),
            source: Source::Gif(source),
        })
    }

    fn open_webp(path: &Path) -> Result<Self, VideoError> {
        let file = File::open(path).map_err(VideoError::open)?;
        let decoder = WebPDecoder::new(BufReader::new(file)).map_err(VideoError::decode)?;
        let (width, height) = decoder.dimensions();
        if width == 0 || height == 0 {
            return Err(VideoError::decode("empty WebP canvas"));
        }
        let animated = decoder.is_animated();
        let frames = decoder.num_frames().max(1) as usize;
        let loop_duration = decoder.loop_duration();
        let anmf_durations = if animated {
            scan_webp_anmf_durations(path).unwrap_or_default()
        } else {
            Vec::new()
        };
        let frame_durations: Vec<u64> = if anmf_durations.len() == frames && !anmf_durations.is_empty() {
            anmf_durations.into_iter().map(|d| u64::from(d.max(1))).collect()
        } else {
            let total = if loop_duration > 0 {
                loop_duration
            } else {
                (frames as u64) * 1_000
            };
            let per = (total / frames.max(1) as u64).max(1);
            vec![per; frames]
        };
        let (frame_starts, sum_ms) = build_timeline(&frame_durations);
        let duration_ms = sum_ms.max(1);
        let mut source = WebpSource {
            decoder: Some(decoder),
            animated,
            next: 0,
        };
        let first = source.frame(path, width, height, 0)?;
        Ok(Self {
            format: VideoFormat::Webp,
            path: path.to_path_buf(),
            width: first.width,
            height: first.height,
            frame_count: frames,
            duration_ms,
            frame_starts,
            frame_durations,
            first_frame: Some(first),
            source: Source::Webp(source),
        })
    }

    fn open_mp4(path: &Path) -> Result<Self, VideoError> {
        let file = File::open(path).map_err(VideoError::open)?;
        let length = file.metadata().map_err(VideoError::open)?.len();
        let reader =
            mp4::Mp4Reader::read_header(BufReader::new(file), length).map_err(VideoError::open)?;
        let (
            track_id,
            sample_count,
            width,
            height,
            track_duration,
            sps,
            pps,
            frame_starts,
            frame_durations,
            sync_frames,
            all_sync,
        ) = {
            let (id, track) = reader
                .tracks()
                .iter()
                .find(|(_, track)| {
                    track
                        .track_type()
                        .map(|kind| kind == mp4::TrackType::Video)
                        .unwrap_or(false)
                })
                .or_else(|| reader.tracks().iter().next())
                .ok_or_else(|| VideoError::decode("MP4 has no video track"))?;
            let count = track.sample_count();
            let (starts, durations) = extract_mp4_vfr_timeline(track, count as usize);
            let (sync_frames, all_sync) = extract_mp4_sync_frames(track, count as usize);
            (
                *id,
                count,
                u32::from(track.width()),
                u32::from(track.height()),
                track.duration(),
                track
                    .sequence_parameter_set()
                    .map_err(VideoError::decode)?
                    .to_vec(),
                track
                    .picture_parameter_set()
                    .map_err(VideoError::decode)?
                    .to_vec(),
                starts,
                durations,
                sync_frames,
                all_sync,
            )
        };
        if sample_count == 0 || width == 0 || height == 0 {
            return Err(VideoError::decode("MP4 has no decodable samples"));
        }
        let header_ms = (track_duration.as_secs_f64() * 1000.0).round().max(1.0) as u64;
        let timeline_ms: u64 = frame_durations.iter().copied().sum();
        let duration_ms = if timeline_ms > 0 { timeline_ms } else { header_ms };
        let source = Mp4Source {
            reader,
            track_id,
            sps,
            pps,
            sync_frames,
            all_sync,
            decoder: None,
            next: 0,
            last: None,
        };
        let mut clip = Self {
            format: VideoFormat::Mp4,
            path: path.to_path_buf(),
            width,
            height,
            frame_count: sample_count as usize,
            duration_ms,
            frame_starts,
            frame_durations,
            first_frame: None,
            source: Source::Mp4(source),
        };
        // 首帧必须可解，否则直接给出可读失败提示。
        let first = clip.frame(0)?;
        if let Source::Mp4(source) = &mut clip.source {
            source.last = Some(first.clone());
        }
        clip.first_frame = Some(first);
        Ok(clip)
    }
}

/// 从每帧时长数组累计生成起点表与总时长。
fn build_timeline(durations: &[u64]) -> (Vec<u64>, u64) {
    let mut starts = Vec::with_capacity(durations.len());
    let mut cursor = 0u64;
    for &dur in durations {
        starts.push(cursor);
        cursor = cursor.saturating_add(dur.max(1));
    }
    (starts, cursor)
}

/// 扫描动画 WebP 的 RIFF `ANMF` 块头提取每帧真实 `duration_ms`（不解码像素）。
fn scan_webp_anmf_durations(path: &Path) -> Result<Vec<u32>, VideoError> {
    let file = File::open(path).map_err(VideoError::open)?;
    let mut reader = BufReader::new(file);
    let mut header = [0u8; 12];
    reader.read_exact(&mut header).map_err(VideoError::decode)?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WEBP" {
        return Err(VideoError::decode("not a WebP RIFF container"));
    }
    let mut durations = Vec::new();
    let mut chunk_hdr = [0u8; 8];
    while reader.read_exact(&mut chunk_hdr).is_ok() {
        let fourcc = &chunk_hdr[0..4];
        let size = u32::from_le_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]);
        let padded = u64::from(size) + u64::from(size & 1);
        if fourcc == b"ANMF" && size >= 16 {
            let mut anmf = [0u8; 16];
            reader.read_exact(&mut anmf).map_err(VideoError::decode)?;
            let dur = u32::from_le_bytes([anmf[12], anmf[13], anmf[14], 0]);
            durations.push(dur.max(1));
            let remaining = padded.saturating_sub(16);
            if remaining > 0 {
                reader
                    .seek(SeekFrom::Current(remaining as i64))
                    .map_err(VideoError::decode)?;
            }
        } else if padded > 0 {
            reader
                .seek(SeekFrom::Current(padded as i64))
                .map_err(VideoError::decode)?;
        }
    }
    Ok(durations)
}

/// 从 MP4 `stts`（Decoding Time to Sample Box）提取每帧精确 VFR 起点与时长（毫秒）。
fn extract_mp4_vfr_timeline(track: &mp4::Mp4Track, sample_count: usize) -> (Vec<u64>, Vec<u64>) {
    let timescale = u64::from(track.timescale().max(1));
    let mut starts = Vec::with_capacity(sample_count);
    let mut durations = Vec::with_capacity(sample_count);
    let mut acc_ticks = 0u64;
    for entry in &track.trak.mdia.minf.stbl.stts.entries {
        let delta = u64::from(entry.sample_delta);
        for _ in 0..entry.sample_count {
            if starts.len() >= sample_count {
                break;
            }
            let start_ms = acc_ticks.saturating_mul(1000) / timescale;
            let next_ticks = acc_ticks.saturating_add(delta);
            let end_ms = next_ticks.saturating_mul(1000) / timescale;
            starts.push(start_ms);
            durations.push(end_ms.saturating_sub(start_ms).max(1));
            acc_ticks = next_ticks;
        }
    }
    if starts.len() < sample_count {
        let fallback_total = (track.duration().as_secs_f64() * 1000.0).round().max(1.0) as u64;
        let per = (fallback_total / sample_count.max(1) as u64).max(1);
        let mut cursor = starts
            .last()
            .copied()
            .zip(durations.last().copied())
            .map(|(s, d)| s + d)
            .unwrap_or(0);
        while starts.len() < sample_count {
            starts.push(cursor);
            durations.push(per);
            cursor = cursor.saturating_add(per);
        }
    }
    (starts, durations)
}

/// 从 MP4 `stss`（Sync Sample Box）提取 0-based 升序关键帧（IDR）列表。
fn extract_mp4_sync_frames(track: &mp4::Mp4Track, sample_count: usize) -> (Vec<usize>, bool) {
    match &track.trak.mdia.minf.stbl.stss {
        Some(stss) => {
            let mut frames: Vec<usize> = stss
                .entries
                .iter()
                .filter_map(|&n| n.checked_sub(1).map(|i| i as usize))
                .filter(|&i| i < sample_count)
                .collect();
            frames.sort_unstable();
            frames.dedup();
            if frames.is_empty() && sample_count > 0 {
                frames.push(0);
            }
            (frames, false)
        }
        None => (Vec::new(), true),
    }
}

/// 只扫描 GIF 帧头：不解像素，不把整段录制读进内存。
fn scan_gif(path: &Path) -> Result<(u32, u32, Vec<u32>), VideoError> {
    let file = File::open(path).map_err(VideoError::open)?;
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    // 只数帧与读时长：跳过 LZW 像素解码。
    options.skip_frame_decoding(true);
    let mut decoder = options
        .read_info(BufReader::new(file))
        .map_err(VideoError::decode)?;
    let width = u32::from(decoder.width());
    let height = u32::from(decoder.height());
    let mut delays = Vec::new();
    while let Some(frame) = decoder.next_frame_info().map_err(VideoError::decode)? {
        // 0 = "尽快播放"；浏览器把它当 100ms，这里保持同样的可读节奏。
        let delay = if frame.delay == 0 {
            100
        } else {
            u32::from(frame.delay) * 10
        };
        delays.push(delay);
    }
    if delays.is_empty() {
        delays.push(100);
    }
    Ok((width, height, delays))
}

fn gif_decoder(path: &Path) -> Result<gif::Decoder<BufReader<File>>, VideoError> {
    let file = File::open(path).map_err(VideoError::open)?;
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    options
        .read_info(BufReader::new(file))
        .map_err(VideoError::decode)
}

impl GifSource {
    fn reset(&mut self, path: &Path) -> Result<(), VideoError> {
        self.decoder = Some(gif_decoder(path)?);
        self.next = 0;
        self.canvas.fill(0);
        self.previous = None;
        Ok(())
    }

    fn frame(
        &mut self,
        path: &Path,
        width: u32,
        height: u32,
        index: usize,
    ) -> Result<Frame, VideoError> {
        if self.decoder.is_none() || index < self.next {
            self.reset(path)?;
        }
        while self.next <= index {
            let frame = {
                let decoder = self.decoder.as_mut().expect("gif decoder reset above");
                decoder
                    .read_next_frame()
                    .map_err(VideoError::decode)?
                    .ok_or_else(|| VideoError::decode("GIF ended before the requested frame"))?
                    .clone()
            };
            self.composite(&frame, width, height);
            let output = self.canvas.clone();
            self.dispose(&frame, width, height);
            self.next += 1;
            if self.next > index {
                return Ok(Frame {
                    width,
                    height,
                    rgba: output,
                    scale: 1.0,
                });
            }
        }
        Ok(Frame {
            width,
            height,
            rgba: self.canvas.clone(),
            scale: 1.0,
        })
    }

    /// 把 GIF 子矩形帧合到画布上；不透明像素覆盖，透明像素保留底层。
    fn composite(&mut self, frame: &gif::Frame<'_>, width: u32, height: u32) {
        let canvas_width = width as usize;
        let canvas_height = height as usize;
        if self.canvas.len() != canvas_width * canvas_height * 4 {
            self.canvas.resize(canvas_width * canvas_height * 4, 0);
        }
        // 先恢复上一帧 `Previous` 留下的区域，再画本帧；本帧若是 Previous，
        // 保存绘制前状态供下一帧恢复。
        if let Some(previous) = self.previous.take() {
            if previous.len() == self.canvas.len() {
                self.canvas.copy_from_slice(&previous);
            }
        }
        if frame.dispose == gif::DisposalMethod::Previous {
            self.previous = Some(self.canvas.clone());
        }
        let left = usize::from(frame.left).min(canvas_width);
        let top = usize::from(frame.top).min(canvas_height);
        let frame_width = usize::from(frame.width).min(canvas_width.saturating_sub(left));
        let frame_height = usize::from(frame.height).min(canvas_height.saturating_sub(top));
        let source_stride = usize::from(frame.width) * 4;
        for y in 0..frame_height {
            for x in 0..frame_width {
                let source = y * source_stride + x * 4;
                if source + 3 >= frame.buffer.len() {
                    continue;
                }
                let alpha = frame.buffer[source + 3];
                if alpha == 0 {
                    continue;
                }
                let destination = ((top + y) * canvas_width + (left + x)) * 4;
                self.canvas[destination..destination + 4]
                    .copy_from_slice(&frame.buffer[source..source + 4]);
            }
        }
    }

    /// 显示后清空 `Background` 区域；`Previous` 在下一帧绘制前恢复。
    fn dispose(&mut self, frame: &gif::Frame<'_>, width: u32, height: u32) {
        if frame.dispose != gif::DisposalMethod::Background {
            return;
        }
        let canvas_width = width as usize;
        let canvas_height = height as usize;
        let left = usize::from(frame.left).min(canvas_width);
        let top = usize::from(frame.top).min(canvas_height);
        let frame_width = usize::from(frame.width).min(canvas_width.saturating_sub(left));
        let frame_height = usize::from(frame.height).min(canvas_height.saturating_sub(top));
        for y in top..top + frame_height {
            for x in left..left + frame_width {
                let destination = (y * canvas_width + x) * 4;
                self.canvas[destination..destination + 4].fill(0);
            }
        }
    }
}

impl WebpSource {
    fn reset(&mut self, path: &Path) -> Result<(), VideoError> {
        let file = File::open(path).map_err(VideoError::open)?;
        let decoder = WebPDecoder::new(BufReader::new(file)).map_err(VideoError::decode)?;
        self.decoder = Some(decoder);
        self.next = 0;
        Ok(())
    }

    fn frame(
        &mut self,
        path: &Path,
        width: u32,
        height: u32,
        index: usize,
    ) -> Result<Frame, VideoError> {
        if !self.animated {
            let file = File::open(path).map_err(VideoError::open)?;
            let mut decoder = WebPDecoder::new(BufReader::new(file)).map_err(VideoError::decode)?;
            let frame = read_webp_frame(&mut decoder, width, height, false)?;
            return Ok(frame);
        }
        if self.decoder.is_none() || index < self.next {
            self.reset(path)?;
        }
        while self.next <= index {
            let frame = {
                let decoder = self.decoder.as_mut().expect("webp decoder reset above");
                read_webp_frame(decoder, width, height, true)?
            };
            self.next += 1;
            if self.next > index {
                return Ok(frame);
            }
        }
        Err(VideoError::decode("WebP frame index out of range"))
    }
}

fn read_webp_frame(
    decoder: &mut WebPDecoder<BufReader<File>>,
    width: u32,
    height: u32,
    animated: bool,
) -> Result<Frame, VideoError> {
    let alpha = decoder.has_alpha();
    let channels = if alpha { 4 } else { 3 };
    let mut buffer = vec![0; width as usize * height as usize * channels];
    if animated {
        decoder
            .read_frame(&mut buffer)
            .map_err(VideoError::decode)?;
    } else {
        decoder
            .read_image(&mut buffer)
            .map_err(VideoError::decode)?;
    }
    let rgba = if alpha {
        buffer
    } else {
        let mut rgba = vec![0; width as usize * height as usize * 4];
        for (source, destination) in buffer.chunks_exact(3).zip(rgba.chunks_exact_mut(4)) {
            destination[0] = source[0];
            destination[1] = source[1];
            destination[2] = source[2];
            destination[3] = 255;
        }
        rgba
    };
    Ok(Frame {
        width,
        height,
        rgba,
        scale: 1.0,
    })
}

impl Mp4Source {
    /// 查找不大于 `index` 的最近 IDR 关键帧序号（0-based）。
    fn nearest_sync_frame(&self, index: usize) -> usize {
        if self.all_sync {
            return index;
        }
        if self.sync_frames.is_empty() {
            return 0;
        }
        let pos = self
            .sync_frames
            .partition_point(|&sync_idx| sync_idx <= index);
        if pos == 0 {
            0
        } else {
            self.sync_frames[pos - 1]
        }
    }

    fn reset_to(&mut self, keyframe: usize) -> Result<(), VideoError> {
        self.decoder = Some(openh264::decoder::Decoder::new().map_err(VideoError::decode)?);
        self.next = keyframe;
        self.last = None;
        Ok(())
    }

    fn frame(&mut self, index: usize) -> Result<Frame, VideoError> {
        if self.decoder.is_some() && self.next == index + 1 {
            if let Some(last) = self.last.clone() {
                return Ok(last);
            }
        }
        let keyframe = self.nearest_sync_frame(index);
        let need_reset = self.decoder.is_none()
            || index < self.next
            || (keyframe > self.next && keyframe <= index);
        if need_reset {
            self.reset_to(keyframe)?;
        }
        let started_at = self.next;
        let mut last = self.last.take();
        while self.next <= index {
            let sample_number = u32::try_from(self.next)
                .ok()
                .and_then(|next| next.checked_add(1))
                .ok_or_else(|| VideoError::decode("MP4 sample index overflow"))?;
            let sample = self
                .reader
                .read_sample(self.track_id, sample_number)
                .map_err(VideoError::decode)?
                .ok_or_else(|| VideoError::decode("MP4 sample missing"))?;
            let mut annexb = Vec::new();
            if sample.is_sync || self.next == 0 || (need_reset && self.next == started_at) {
                for parameter in [&self.sps, &self.pps] {
                    annexb.extend_from_slice(&[0, 0, 0, 1]);
                    annexb.extend_from_slice(parameter);
                }
            }
            for unit in annex_b_units(&sample.bytes) {
                annexb.extend_from_slice(&[0, 0, 0, 1]);
                annexb.extend_from_slice(unit);
            }
            let decoder = self.decoder.as_mut().expect("mp4 decoder reset above");
            if let Some(picture) = decoder.decode(&annexb).map_err(VideoError::decode)? {
                let (width, height) = picture.dimensions();
                let mut rgba = vec![0; width * height * 4];
                picture.write_rgba8(&mut rgba);
                last = Some(Frame {
                    width: width as u32,
                    height: height as u32,
                    rgba,
                    scale: 1.0,
                });
            }
            self.next += 1;
        }
        self.last = last.clone();
        last.ok_or_else(|| VideoError::decode("openh264 produced no picture for this sample"))
    }
}

/// AVCC（4 字节长度前缀）样本 → NAL 列表。
fn annex_b_units(sample: &[u8]) -> Vec<&[u8]> {
    let mut units = Vec::new();
    let mut offset = 0usize;
    while offset + 4 <= sample.len() {
        let size = u32::from_be_bytes(sample[offset..offset + 4].try_into().unwrap()) as usize;
        let start = offset + 4;
        let end = start.saturating_add(size);
        if size == 0 || end > sample.len() {
            break;
        }
        units.push(&sample[start..end]);
        offset = end;
    }
    if units.is_empty() {
        // 少数封装把 Annex B 直接写进样本：按起始码切分。
        let mut remaining = sample;
        while let Some(position) = find_start_code(remaining) {
            let body = &remaining[position..];
            let code = if body.starts_with(&[0, 0, 0, 1]) {
                4
            } else {
                3
            };
            let rest = &body[code..];
            let end = find_start_code(rest).unwrap_or(rest.len());
            if end > 0 {
                units.push(&rest[..end]);
            }
            remaining = &rest[end..];
        }
    }
    units
}

fn find_start_code(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == [0, 0, 0, 1])
        .or_else(|| bytes.windows(3).position(|window| window == [0, 0, 1]))
}

#[derive(Debug, Clone)]
struct ClipMeta {
    format: VideoFormat,
    width: u32,
    height: u32,
    frame_count: usize,
    duration_ms: u64,
    frame_starts: Vec<u64>,
    frame_durations: Vec<u64>,
}

impl ClipMeta {
    fn index_at(&self, position_ms: u64) -> usize {
        if self.frame_count <= 1 {
            return 0;
        }
        if !self.frame_starts.is_empty() {
            let index = self
                .frame_starts
                .partition_point(|start| *start <= position_ms)
                .saturating_sub(1);
            return index.min(self.frame_starts.len().saturating_sub(1));
        }
        let count = self.frame_count as u64;
        let per = (self.duration_ms / count.max(1)).max(1);
        ((position_ms / per) as usize).min(self.frame_count - 1)
    }

    fn frame_start_ms(&self, index: usize) -> u64 {
        if let Some(&start) = self.frame_starts.get(index) {
            return start;
        }
        let count = self.frame_count as u64;
        let per = (self.duration_ms / count.max(1)).max(1);
        per * index as u64
    }

    fn frame_end_ms(&self, index: usize) -> u64 {
        let start = self.frame_start_ms(index);
        let dur = self
            .frame_durations
            .get(index)
            .copied()
            .unwrap_or_else(|| (self.duration_ms / self.frame_count.max(1) as u64).max(1));
        start.saturating_add(dur).min(self.duration_ms)
    }
}

struct WorkerState {
    pending: Option<(u64, usize)>,
    shutdown: bool,
}

struct DecodedFrame {
    request_id: u64,
    index: usize,
    result: Result<Frame, VideoError>,
}

/// 后台解码线程：最新请求覆盖旧请求，避免快速拖动进度条时积压解码队列；
/// 销毁时同步退出并关闭底层文件句柄，避免 Windows 删除临时文件受阻。
struct AsyncVideoDecoder {
    shared: Arc<(Mutex<WorkerState>, Condvar)>,
    receiver: mpsc::Receiver<DecodedFrame>,
    handle: Option<JoinHandle<()>>,
}

impl AsyncVideoDecoder {
    fn spawn(mut clip: VideoClip) -> Self {
        let shared = Arc::new((
            Mutex::new(WorkerState {
                pending: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let (sender, receiver) = mpsc::channel();
        let runner = move || {
            let (lock, cvar) = &*worker_shared;
            loop {
                let (request_id, index) = {
                    let mut state = lock
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    while !state.shutdown && state.pending.is_none() {
                        state = cvar
                            .wait(state)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    if state.shutdown {
                        break;
                    }
                    state.pending.take().expect("pending request checked")
                };
                let result = clip.frame(index);
                let message = DecodedFrame {
                    request_id,
                    index,
                    result,
                };
                if sender.send(message).is_err() {
                    break;
                }
            }
        };
        let handle = std::thread::Builder::new()
            .name("cropmark-video-decode".into())
            .spawn(runner)
            .ok();
        Self {
            shared,
            receiver,
            handle,
        }
    }

    fn request(&self, request_id: u64, index: usize) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending = Some((request_id, index));
        cvar.notify_one();
    }

    fn cancel_pending(&self) {
        let (lock, _) = &*self.shared;
        let mut state = lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending = None;
    }

    fn poll_latest(&self) -> Option<DecodedFrame> {
        let mut latest = None;
        while let Ok(frame) = self.receiver.try_recv() {
            latest = Some(frame);
        }
        latest
    }
}

impl Drop for AsyncVideoDecoder {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut state = lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.shutdown = true;
            state.pending = None;
            cvar.notify_one();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

enum DecoderBackend {
    Sync(Box<VideoClip>),
    Async(AsyncVideoDecoder),
}

/// 播放状态：时间轴、首尾裁剪区间（Trim）、单帧步进、播放/暂停与当前帧解码。
pub struct VideoPlayback {
    meta: ClipMeta,
    backend: DecoderBackend,
    position_ms: u64,
    trim_start_ms: u64,
    trim_end_ms: u64,
    playing: bool,
    frame_index: Option<usize>,
    requested_index: Option<usize>,
    request_id: u64,
    frame: Option<Frame>,
    error: Option<String>,
    last_update: Instant,
    /// 循环播放：录制预览反复在裁剪区间内播放直到保存/丢弃。
    looping: bool,
}

impl VideoPlayback {
    /// 同步打开与解码（确定性测试与无头校验路径）。
    pub fn open(path: &Path) -> Result<Self, VideoError> {
        let mut clip = VideoClip::open(path)?;
        let meta = clip.meta();
        let trim_end_ms = meta.duration_ms.max(1);
        let first = clip.take_first_frame();
        let has_first = first.is_some();
        let mut playback = Self {
            meta,
            backend: DecoderBackend::Sync(Box::new(clip)),
            position_ms: 0,
            trim_start_ms: 0,
            trim_end_ms,
            playing: true,
            frame_index: has_first.then_some(0),
            requested_index: has_first.then_some(0),
            request_id: 0,
            frame: first,
            error: None,
            last_update: Instant::now(),
            looping: true,
        };
        if !has_first {
            playback.request_frame(0);
        }
        Ok(playback)
    }

    /// 异步打开：首帧立即可用，后续帧解码全部在后台解码线程执行，不阻塞 UI。
    pub fn open_async(path: &Path) -> Result<Self, VideoError> {
        let mut clip = VideoClip::open(path)?;
        let meta = clip.meta();
        let trim_end_ms = meta.duration_ms.max(1);
        let first = clip.take_first_frame();
        // MP4 的 OpenH264 解码器在后台线程首次需要时再初始化，避免跨线程转移或重复持有。
        if let Source::Mp4(source) = &mut clip.source {
            source.decoder = None;
            source.next = 0;
        }
        let worker = AsyncVideoDecoder::spawn(clip);
        let has_first = first.is_some();
        let mut playback = Self {
            meta,
            backend: DecoderBackend::Async(worker),
            position_ms: 0,
            trim_start_ms: 0,
            trim_end_ms,
            playing: true,
            frame_index: has_first.then_some(0),
            requested_index: has_first.then_some(0),
            request_id: 0,
            frame: first,
            error: None,
            last_update: Instant::now(),
            looping: true,
        };
        if !has_first {
            playback.request_frame(0);
        }
        Ok(playback)
    }

    pub fn duration_ms(&self) -> u64 {
        self.meta.duration_ms
    }

    pub fn frame_count(&self) -> usize {
        self.meta.frame_count
    }

    pub fn current_frame_index(&self) -> usize {
        self.frame_index
            .unwrap_or_else(|| self.meta.index_at(self.position_ms))
    }

    pub fn trim_range_ms(&self) -> (u64, u64) {
        (self.trim_start_ms, self.trim_end_ms)
    }

    pub fn trimmed_duration_ms(&self) -> u64 {
        self.trim_end_ms.saturating_sub(self.trim_start_ms).max(1)
    }

    pub fn is_trimmed(&self) -> bool {
        self.trim_start_ms > 0 || self.trim_end_ms < self.meta.duration_ms
    }

    /// 设置裁剪起止毫秒，自动维持 `0 <= start < end <= duration_ms` 并把播放头钳制进有效区间。
    pub fn set_trim_range_ms(&mut self, start_ms: u64, end_ms: u64) {
        let total = self.meta.duration_ms.max(1);
        let min_span = total.clamp(1, 50);
        let start = start_ms.min(total.saturating_sub(min_span));
        let end = end_ms.clamp(start.saturating_add(min_span).min(total), total);
        self.trim_start_ms = start;
        self.trim_end_ms = end.max(start.saturating_add(1).min(total));
        if self.position_ms < self.trim_start_ms || self.position_ms >= self.trim_end_ms {
            self.seek_ms(self.trim_start_ms);
        }
    }

    pub fn set_trim_start_to_current(&mut self) {
        let start = self.position_ms;
        let end = self.trim_end_ms;
        self.set_trim_range_ms(start, end);
    }

    pub fn set_trim_end_to_current(&mut self) {
        let idx = self.current_frame_index();
        let end = self.meta.frame_end_ms(idx).max(self.position_ms.saturating_add(1));
        self.set_trim_range_ms(self.trim_start_ms, end);
    }

    pub fn reset_trim(&mut self) {
        self.trim_start_ms = 0;
        self.trim_end_ms = self.meta.duration_ms.max(1);
    }

    /// 暂停并单帧前后步进（`delta = -1` 上一帧，`delta = 1` 下一帧）。
    pub fn step_frame(&mut self, delta: isize) {
        self.playing = false;
        let current = self.current_frame_index();
        let max_idx = self.meta.frame_count.saturating_sub(1);
        let next_idx = current.saturating_add_signed(delta).min(max_idx);
        self.position_ms = self.meta.frame_start_ms(next_idx);
        self.request_frame(next_idx);
        self.last_update = Instant::now();
    }

    pub fn seek_ms(&mut self, position_ms: u64) {
        self.position_ms = position_ms.min(self.meta.duration_ms);
        let index = self.meta.index_at(self.position_ms);
        self.request_frame(index);
        self.last_update = Instant::now();
    }

    pub fn position_ms(&self) -> u64 {
        self.position_ms
    }

    /// 0.0–1.0；无时长时回 0。
    pub fn progress(&self) -> f32 {
        if self.meta.duration_ms == 0 {
            return 0.0;
        }
        (self.position_ms as f32 / self.meta.duration_ms as f32).clamp(0.0, 1.0)
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// 后台解码线程是否仍有尚未送达的目标帧。
    pub fn is_decoding(&self) -> bool {
        self.error.is_none()
            && self
                .requested_index
                .is_some_and(|requested| self.frame_index != Some(requested))
    }

    pub fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        self.last_update = Instant::now();
    }

    pub fn toggle_playing(&mut self) {
        self.set_playing(!self.playing);
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn frame(&self) -> Option<&Frame> {
        self.frame.as_ref()
    }

    pub fn width(&self) -> u32 {
        self.meta.width
    }

    pub fn height(&self) -> u32 {
        self.meta.height
    }

    pub fn format(&self) -> VideoFormat {
        self.meta.format
    }

    /// 收取后台解码线程已完成的最新帧；非阻塞，并按代次丢弃过期结果。
    pub fn poll_decoded(&mut self) -> bool {
        let decoded = match &self.backend {
            DecoderBackend::Sync(_) => None,
            DecoderBackend::Async(worker) => worker.poll_latest(),
        };
        let Some(decoded) = decoded else {
            return false;
        };
        if decoded.request_id != self.request_id {
            return false;
        }
        match decoded.result {
            Ok(frame) => {
                self.frame = Some(frame);
                self.frame_index = Some(decoded.index);
                self.error = None;
            }
            Err(error) => {
                self.error = Some(error.message());
                self.playing = false;
                self.requested_index = None;
            }
        }
        true
    }

    /// 推进时间轴；在裁剪区间 `[trim_start_ms, trim_end_ms)` 内循环回放。
    pub fn advance(&mut self, now: Instant) {
        self.poll_decoded();
        let elapsed = now.saturating_duration_since(self.last_update);
        self.last_update = now;
        if !self.playing || self.error.is_some() {
            return;
        }
        let start = self.trim_start_ms;
        let end = self.trim_end_ms.max(start.saturating_add(1));
        let span = end.saturating_sub(start).max(1);
        let next_pos = self.position_ms.saturating_add(elapsed.as_millis() as u64);
        if next_pos < start {
            self.position_ms = start;
        } else if next_pos >= end {
            self.position_ms = if self.looping {
                start + ((next_pos - start) % span)
            } else {
                end.saturating_sub(1)
            };
            self.playing = self.looping;
        } else {
            self.position_ms = next_pos;
        }
        let index = self.meta.index_at(self.position_ms);
        if self.requested_index != Some(index) && self.frame_index != Some(index) {
            self.request_frame(index);
        }
    }

    /// 跳到 0.0–1.0 的进度位置；暂停时只换帧。
    pub fn seek(&mut self, fraction: f32) {
        let fraction = fraction.clamp(0.0, 1.0);
        let target_ms = (f64::from(fraction) * self.meta.duration_ms as f64).round() as u64;
        self.seek_ms(target_ms);
    }

    fn request_frame(&mut self, index: usize) {
        if self.frame_index == Some(index) && self.frame.is_some() {
            // 命中当前帧缓存时推进代次并清空待解码槽，防止在途旧请求回来覆盖当前帧并卡死 is_decoding()。
            self.request_id = self.request_id.wrapping_add(1);
            if let DecoderBackend::Async(worker) = &self.backend {
                worker.cancel_pending();
            }
            self.requested_index = Some(index);
            return;
        }
        if self.requested_index == Some(index) && self.error.is_none() {
            return;
        }
        self.request_id = self.request_id.wrapping_add(1);
        self.requested_index = Some(index);
        match &mut self.backend {
            DecoderBackend::Sync(clip) => match clip.frame(index) {
                Ok(frame) => {
                    self.frame = Some(frame);
                    self.frame_index = Some(index);
                    self.error = None;
                }
                Err(error) => {
                    self.error = Some(error.message());
                    self.playing = false;
                }
            },
            DecoderBackend::Async(worker) => {
                worker.request(self.request_id, index);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrimDragHandle {
    Start,
    End,
    Playhead,
}

/// 预览窗口里的播放与裁剪导出面板：后台解码画面、播放/暂停、单帧步进、
/// 可视化首尾裁剪条、分辨率缩放、画质档位、MP4 跨格式导出与实时预估文件体积。
pub struct VideoView {
    playback: VideoPlayback,
    texture: Option<egui::TextureHandle>,
    texture_index: Option<usize>,
    label: String,
    source_bytes: u64,
    scale: ExportScale,
    quality: ExportQuality,
    source_quality: ExportQuality,
    target_format: Option<RecordFormat>,
    speed: crate::record::save::ExportSpeed,
    target_fps: Option<u32>,
    dragging_trim: Option<TrimDragHandle>,
    /// 上一帧按实际宽度与控件状态实测的非视频区总高度 `(width, is_trimmed, has_error, height)`。
    measured_controls: Option<(f32, bool, bool, f32)>,
}

impl VideoView {
    pub fn open(path: &Path, label: impl Into<String>) -> Result<Self, VideoError> {
        let source_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let default_quality = crate::context::get()
            .map(|ctx| ctx.settings().export.quality)
            .unwrap_or(ExportQuality::High);
        Ok(Self {
            playback: VideoPlayback::open_async(path)?,
            texture: None,
            texture_index: None,
            label: label.into(),
            source_bytes,
            scale: ExportScale::Original,
            quality: default_quality,
            source_quality: default_quality,
            target_format: None,
            speed: crate::record::save::ExportSpeed::Normal,
            target_fps: None,
            dragging_trim: None,
            measured_controls: None,
        })
    }

    fn t(&self, key: &str) -> String {
        i18n::t(key)
    }

    pub fn playback(&self) -> &VideoPlayback {
        &self.playback
    }

    pub fn playback_mut(&mut self) -> &mut VideoPlayback {
        &mut self.playback
    }

    pub fn scale(&self) -> ExportScale {
        self.scale
    }

    pub fn set_scale(&mut self, scale: ExportScale) {
        self.scale = scale;
    }

    pub fn quality(&self) -> ExportQuality {
        self.quality
    }

    pub fn set_quality(&mut self, quality: ExportQuality) {
        self.quality = quality;
    }

    pub fn target_format(&self) -> RecordFormat {
        self.target_format.unwrap_or_else(|| self.record_format())
    }

    pub fn set_target_format(&mut self, format: Option<RecordFormat>) {
        self.target_format = format.filter(|&f| f != self.record_format());
    }

    fn record_format(&self) -> RecordFormat {
        match self.playback.format() {
            VideoFormat::Gif => RecordFormat::Gif,
            VideoFormat::Webp => RecordFormat::Webp,
            VideoFormat::Mp4 => RecordFormat::Mp4,
        }
    }

    pub fn export_options(&self) -> RecordExportOptions {
        let (trim_start_ms, trim_end_ms) = self.playback.trim_range_ms();
        RecordExportOptions {
            trim_start_ms,
            trim_end_ms,
            scale: self.scale,
            quality: self.quality,
            source_quality: self.source_quality,
            target_format: self.target_format,
            speed: self.speed,
            target_fps: self.target_fps,
        }
    }

    pub fn estimated_bytes(&self) -> u64 {
        estimate_export_bytes(
            self.source_bytes,
            self.playback.duration_ms(),
            self.record_format(),
            self.export_options(),
        )
    }

    /// 播放层每帧调用：收取后台解码帧、推进时间轴、画播放器与裁剪/导出参数卡片。返回是否仍需连续重绘。
    pub fn ui(&mut self, ui: &mut egui::Ui, now: Instant) -> bool {
        self.playback.advance(now);
        if let Some(index) = self.playback.frame_index {
            if self.texture_index != Some(index) {
                self.upload(ui.ctx(), index);
                self.texture_index = Some(index);
            }
        }
        let palette = Palette::from_ui(ui);
        ui.spacing_mut().item_spacing.y = 6.0;
        let size = ui.available_size();
        let is_mp4 = self.playback.format() == VideoFormat::Mp4;
        let is_trimmed = self.playback.is_trimmed();
        let has_error = self.playback.error().is_some();
        // R9: 动态按实际控件高度计算视频舞台高度（优先复用同宽/同状态实测值，
        // 首帧或窗口缩放时按宽幅与 MP4 跨格式换行预估，确保在 880×620 与 640×440 均零溢出）。
        let estimated_controls = {
            let options_rows = if is_mp4 {
                if size.x < 700.0 {
                    84.0
                } else if size.x < 1040.0 {
                    56.0
                } else {
                    28.0
                }
            } else if size.x < 680.0 {
                56.0
            } else {
                28.0
            };
            let hint_h = if size.x < 560.0 { 34.0 } else { 20.0 };
            let error_h = if has_error { 22.0 } else { 0.0 };
            // 视频框内边距(12) + 裁剪轨(22) + 播放行(32) + 各行间紧凑间距与缓冲
            12.0 + 22.0 + 32.0 + options_rows + hint_h + error_h + 34.0
        };
        let controls = self
            .measured_controls
            .filter(|&(w, trimmed, err, _)| {
                (w - size.x).abs() <= 2.0 && trimmed == is_trimmed && err == has_error
            })
            .map(|(_, _, _, h)| h)
            .unwrap_or(estimated_controls);
        let image_height = (size.y - controls).max(64.0);
        let start_y = ui.cursor().top();
        let mut toggle = false;

        // R9: 播放器快捷键：Space 播放/暂停、←/→ 单帧步进、I/O 设定裁剪首尾。
        if !ui.ctx().egui_wants_keyboard_input() {
            let (space, left, right, key_i, key_o) = ui.input_mut(|input| {
                (
                    input.consume_key(egui::Modifiers::NONE, egui::Key::Space),
                    input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft),
                    input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight),
                    input.consume_key(egui::Modifiers::NONE, egui::Key::I),
                    input.consume_key(egui::Modifiers::NONE, egui::Key::O),
                )
            });
            if space {
                toggle = true;
            }
            if left {
                self.playback.step_frame(-1);
            }
            if right {
                self.playback.step_frame(1);
            }
            if key_i {
                self.playback.set_trim_start_to_current();
            }
            if key_o {
                self.playback.set_trim_end_to_current();
            }
        }

        let loading_text = self.t("record.preview.loading");
        EguiFrame::new()
            .fill(palette.panel)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(6))
            .show(ui, |ui| {
                let stage_w = ui.available_width().max(64.0);
                ui.allocate_ui(egui::vec2(stage_w, image_height), |ui| {
                    ui.centered_and_justified(|ui| {
                        if let Some(texture) = &self.texture {
                            let (width, height) = self
                                .playback
                                .frame()
                                .map(|frame| (frame.width as f32, frame.height as f32))
                                .unwrap_or((
                                    self.playback.width().max(1) as f32,
                                    self.playback.height().max(1) as f32,
                                ));
                            let scale = (stage_w / width).min(image_height / height).max(0.01);
                            let desired = egui::vec2(width * scale, height * scale);
                            let image = ui.add(
                                egui::Image::from_texture(texture)
                                    .fit_to_exact_size(desired)
                                    .corner_radius(CornerRadius::same(6))
                                    .sense(egui::Sense::click()),
                            );
                            if image.clicked() {
                                toggle = true;
                            }
                        } else if let Some(error) = self.playback.error() {
                            ui.label(RichText::new(error).small().color(palette.danger));
                        } else {
                            ui.label(RichText::new(&loading_text).small().color(palette.muted));
                        }
                    });
                });
            });

        ui.add_space(4.0);
        self.trim_timeline_ui(ui, palette);

        ui.add_space(2.0);
        let pause_label = self.t("record.bar.pause");
        let resume_label = self.t("record.bar.resume");
        let toggle_hint = self.t("record.bar.toggle_title");
        let prev_hint = self.t("record.trim.prev_frame");
        let next_hint = self.t("record.trim.next_frame");
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let playing = self.playback.is_playing();
            let label = if playing { &pause_label } else { &resume_label };
            if design::action(ui, if playing { "pause" } else { "play" }, label, true)
                .on_hover_text(&toggle_hint)
                .clicked()
            {
                toggle = true;
            }
            if ui.small_button("<").on_hover_text(&prev_hint).clicked() {
                self.playback.step_frame(-1);
            }
            if ui.small_button(">").on_hover_text(&next_hint).clicked() {
                self.playback.step_frame(1);
            }
            let (trim_s, trim_e) = self.playback.trim_range_ms();
            let time_text = if self.playback.is_trimmed() {
                format!(
                    "{} ({}-{})",
                    format_time(self.playback.trimmed_duration_ms()),
                    format_time(trim_s),
                    format_time(trim_e)
                )
            } else {
                format!(
                    "{} / {}",
                    format_time(self.playback.position_ms()),
                    format_time(self.playback.duration_ms())
                )
            };
            ui.label(
                RichText::new(time_text)
                    .font(FontId::monospace(11.5))
                    .color(palette.ink),
            );
            if !self.label.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(&self.label).small().color(palette.muted));
                });
            }
        });

        ui.add_space(2.0);
        let set_start_label = self.t("record.trim.set_start");
        let set_start_hint = self.t("record.trim.set_start_hint");
        let set_end_label = self.t("record.trim.set_end");
        let set_end_hint = self.t("record.trim.set_end_hint");
        let reset_label = self.t("record.trim.reset");
        let q_labels = [
            (ExportQuality::High, self.t("settings.export.quality.high")),
            (
                ExportQuality::Medium,
                self.t("settings.export.quality.medium"),
            ),
            (ExportQuality::Low, self.t("settings.export.quality.low")),
        ];
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
            if ui
                .small_button(&set_start_label)
                .on_hover_text(&set_start_hint)
                .clicked()
            {
                self.playback.set_trim_start_to_current();
            }
            if ui
                .small_button(&set_end_label)
                .on_hover_text(&set_end_hint)
                .clicked()
            {
                self.playback.set_trim_end_to_current();
            }
            if self.playback.is_trimmed() && ui.small_button(&reset_label).clicked() {
                self.playback.reset_trim();
            }
            ui.separator();
            for candidate in ExportScale::ALL {
                if design::pill_filter(ui, candidate.label(), self.scale == candidate, None)
                    .clicked()
                {
                    self.scale = candidate;
                }
            }
            ui.separator();
            for (q, label) in &q_labels {
                if design::pill_filter(ui, label, self.quality == *q, None).clicked() {
                    self.quality = *q;
                }
            }
            // R9: 源为 MP4 时支持在剪辑窗直接跨格式导出为 GIF 或动画 WebP。
            if self.playback.format() == VideoFormat::Mp4 {
                ui.separator();
                ui.label(
                    RichText::new(self.t("record.preview.export_format"))
                        .small()
                        .color(palette.muted),
                );
                let active_fmt = self.target_format();
                for candidate in [RecordFormat::Mp4, RecordFormat::Gif, RecordFormat::Webp] {
                    if design::pill_filter(ui, candidate.label(), active_fmt == candidate, None)
                        .clicked()
                    {
                        self.set_target_format(Some(candidate));
                        // 切换到 MP4 时清空 GIF/WebP 降帧覆盖。
                        if candidate == RecordFormat::Mp4 {
                            self.target_fps = None;
                        }
                    }
                }
            }
            // 倍速导出控制（0.5× / 1× / 1.5× / 2×）
            ui.separator();
            ui.label(
                RichText::new(self.t("record.preview.export_speed"))
                    .small()
                    .color(palette.muted),
            );
            for candidate in crate::record::save::ExportSpeed::ALL {
                if design::pill_filter(ui, candidate.label(), self.speed == candidate, None)
                    .clicked()
                {
                    self.speed = candidate;
                }
            }
            // GIF / 动画 WebP 目标帧率降采样（默认自动，或降至 10 / 15 fps 大幅缩减体积）
            if matches!(self.target_format(), RecordFormat::Gif | RecordFormat::Webp) {
                ui.separator();
                let auto_label = self.t("record.preview.export_fps_auto");
                for (fps_opt, label) in [
                    (None, auto_label.as_str()),
                    (Some(15u32), "15fps"),
                    (Some(10u32), "10fps"),
                ] {
                    if design::pill_filter(ui, label, self.target_fps == fps_opt, None).clicked() {
                        self.target_fps = fps_opt;
                    }
                }
            }
            let est = crate::record::save::format_file_size(self.estimated_bytes());
            let (out_w, out_h) = self.scale.scaled_dimensions(
                self.playback.width(),
                self.playback.height(),
                self.target_format(),
            );
            ui.label(
                RichText::new(format!(
                    "{} · {out_w}×{out_h} · ~{est}",
                    self.target_format().label()
                ))
                .font(FontId::monospace(10.5))
                .color(palette.muted),
            );
        });

        ui.label(
            RichText::new(self.t("record.preview.shortcuts_hint"))
                .small()
                .color(palette.muted),
        );

        if toggle {
            self.playback.toggle_playing();
        }
        if let Some(error) = self.playback.error() {
            ui.label(RichText::new(error).small().color(palette.danger));
        }
        let actual_controls = (ui.cursor().top() - start_y - image_height).max(0.0);
        let needs_remeasure = match self.measured_controls {
            Some((w, trimmed, err, prev_h)) => {
                (w - size.x).abs() > 2.0
                    || trimmed != is_trimmed
                    || err != has_error
                    || (prev_h - actual_controls).abs() > 1.0
            }
            None => (controls - actual_controls).abs() > 1.0,
        };
        self.measured_controls = Some((size.x, is_trimmed, has_error, actual_controls));
        if needs_remeasure {
            ui.ctx().request_repaint();
        }
        self.playback.is_playing() || self.playback.is_decoding()
    }

    /// 可视化首尾裁剪条 + 进度拖动轨。
    fn trim_timeline_ui(&mut self, ui: &mut egui::Ui, palette: Palette) {
        let total_ms = self.playback.duration_ms().max(1);
        let (trim_start_ms, trim_end_ms) = self.playback.trim_range_ms();
        let start_frac = (trim_start_ms as f32 / total_ms as f32).clamp(0.0, 1.0);
        let end_frac = (trim_end_ms as f32 / total_ms as f32).clamp(0.0, 1.0);
        let pos_frac = self.playback.progress();

        let track_w = ui.available_width().max(80.0);
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(track_w, 22.0), Sense::click_and_drag());
        ui.ctx().accesskit_node_builder(resp.id, |node| {
            node.set_label(i18n::t("record.bar.time_title"));
        });

        let bar = Rect::from_min_max(
            Pos2::new(rect.min.x + 6.0, rect.center().y - 5.0),
            Pos2::new(rect.max.x - 6.0, rect.center().y + 5.0),
        );
        let bw = bar.width().max(1.0);
        let x_start = bar.min.x + bw * start_frac;
        let x_end = bar.min.x + bw * end_frac;
        let x_pos = bar.min.x + bw * pos_frac;

        let frac_from_x = |x: f32| -> f32 { ((x - bar.min.x) / bw).clamp(0.0, 1.0) };
        let ms_from_x = |x: f32| -> u64 { (f64::from(frac_from_x(x)) * total_ms as f64).round() as u64 };

        if let Some(hover) = resp.hover_pos() {
            if (hover.x - x_start).abs() <= 8.0 || (hover.x - x_end).abs() <= 8.0 {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            }
        }
        if resp.drag_started() {
            if let Some(pt) = resp.interact_pointer_pos() {
                let d_start = (pt.x - x_start).abs();
                let d_end = (pt.x - x_end).abs();
                self.dragging_trim = if d_start <= 10.0 && d_start <= d_end {
                    Some(TrimDragHandle::Start)
                } else if d_end <= 10.0 {
                    Some(TrimDragHandle::End)
                } else {
                    Some(TrimDragHandle::Playhead)
                };
            }
        }
        if resp.dragged() {
            if let Some(pt) = resp.interact_pointer_pos() {
                let target = ms_from_x(pt.x);
                match self.dragging_trim.unwrap_or(TrimDragHandle::Playhead) {
                    TrimDragHandle::Start => {
                        self.playback.set_playing(false);
                        self.playback.set_trim_range_ms(target, trim_end_ms);
                        self.playback.seek_ms(self.playback.trim_range_ms().0);
                    }
                    TrimDragHandle::End => {
                        self.playback.set_playing(false);
                        self.playback.set_trim_range_ms(trim_start_ms, target);
                        self.playback.seek_ms(self.playback.trim_range_ms().1.saturating_sub(1));
                    }
                    TrimDragHandle::Playhead => {
                        self.playback.seek(frac_from_x(pt.x));
                    }
                }
            }
        } else if resp.clicked() {
            if let Some(pt) = resp.interact_pointer_pos() {
                self.playback.seek(frac_from_x(pt.x));
            }
        }
        if resp.drag_stopped() {
            self.dragging_trim = None;
        }

        let painter = ui.painter();
        // 背景轨道
        painter.rect_filled(bar, CornerRadius::same(4), palette.panel);
        // 选中有效裁剪区间
        let active_rect = Rect::from_min_max(Pos2::new(x_start, bar.min.y), Pos2::new(x_end, bar.max.y));
        painter.rect_filled(
            active_rect,
            CornerRadius::same(3),
            palette.accent.gamma_multiply(0.32),
        );
        painter.rect_stroke(
            active_rect,
            CornerRadius::same(3),
            Stroke::new(1.5, palette.accent),
            egui::StrokeKind::Inside,
        );
        // 起止手柄
        for hx in [x_start, x_end] {
            let handle = Rect::from_center_size(Pos2::new(hx, bar.center().y), Vec2::new(6.0, 16.0));
            painter.rect_filled(handle, CornerRadius::same(2), palette.accent);
        }
        // 播放头
        painter.line_segment(
            [Pos2::new(x_pos, rect.min.y + 1.0), Pos2::new(x_pos, rect.max.y - 1.0)],
            Stroke::new(2.0, palette.ink),
        );
        painter.circle_filled(Pos2::new(x_pos, bar.center().y), 4.0, palette.ink);
    }

    fn upload(&mut self, ctx: &egui::Context, index: usize) {
        let Some(frame) = self.playback.frame() else {
            return;
        };
        let expected = frame.width as usize * frame.height as usize * 4;
        if frame.width == 0 || frame.height == 0 || frame.rgba.len() != expected {
            return;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &frame.rgba,
        );
        let handle = ctx.load_texture(
            format!("record-preview-{index}"),
            image,
            egui::TextureOptions::LINEAR,
        );
        self.texture = Some(handle);
    }
}

pub fn format_time(ms: u64) -> String {
    let total_seconds = ms / 1000;
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    format!("{minutes:02}:{seconds:02}")
}
