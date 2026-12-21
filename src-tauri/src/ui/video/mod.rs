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
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use egui::{CornerRadius, FontId, Frame as EguiFrame, Margin, RichText, Stroke};
use image_webp::WebPDecoder;
use openh264::formats::YUVSource;

use crate::capture::buffer::Frame;
use crate::i18n;

use super::design::{self, BadgeTone};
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

/// 按文件打开一帧序列。每种格式只在解码当前帧时占用一份 RGBA。
pub struct VideoClip {
    format: VideoFormat,
    path: PathBuf,
    width: u32,
    height: u32,
    frame_count: usize,
    duration_ms: u64,
    first_frame: Option<Frame>,
    source: Source,
}

enum Source {
    Gif(GifSource),
    Webp(WebpSource),
    Mp4(Mp4Source),
}

struct GifSource {
    /// 预先扫描得到的每帧时长（毫秒）；只解码帧头，不解像素。
    delays: Vec<u32>,
    /// 每帧起点（毫秒），二分定位播放帧。
    starts: Vec<u64>,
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

    /// 第 `index` 帧的起点（毫秒）。时间轴按每帧实际时长累计。
    pub fn frame_start_ms(&self, index: usize) -> u64 {
        match &self.source {
            Source::Gif(gif) => gif.starts.get(index).copied().unwrap_or(0),
            Source::Webp(_) | Source::Mp4(_) => {
                let count = self.frame_count() as u64;
                let per = (self.duration_ms / count.max(1)).max(1);
                per * index as u64
            }
        }
    }

    /// 第 `index` 帧的显示时长（毫秒）。
    pub fn frame_duration_ms(&self, index: usize) -> u64 {
        match &self.source {
            Source::Gif(gif) => gif.delays.get(index).copied().map(u64::from).unwrap_or(100),
            Source::Webp(_) | Source::Mp4(_) => {
                let count = self.frame_count() as u64;
                (self.duration_ms / count.max(1)).max(1)
            }
        }
    }

    /// 时间轴位置对应的帧序号。
    pub fn index_at(&self, position_ms: u64) -> usize {
        if self.frame_count() <= 1 {
            return 0;
        }
        if let Source::Gif(gif) = &self.source {
            // `starts` 已按时间升序：找最后一个 <= position 的帧。
            let index = gif
                .starts
                .partition_point(|start| *start <= position_ms)
                .saturating_sub(1);
            return index.min(gif.starts.len().saturating_sub(1));
        }
        let count = self.frame_count() as u64;
        let per = (self.duration_ms / count.max(1)).max(1);
        ((position_ms / per) as usize).min(self.frame_count() - 1)
    }

    /// 解码第 `index` 帧。顺序播放只前进；回退/跳转会重建解码器。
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
        let gif_starts = match &self.source {
            Source::Gif(gif) => gif.starts.clone(),
            Source::Webp(_) | Source::Mp4(_) => Vec::new(),
        };
        ClipMeta {
            format: self.format,
            width: self.width,
            height: self.height,
            frame_count: self.frame_count(),
            duration_ms: self.duration_ms,
            gif_starts,
        }
    }

    fn take_first_frame(&mut self) -> Option<Frame> {
        self.first_frame.take()
    }

    fn open_gif(path: &Path) -> Result<Self, VideoError> {
        let (width, height, delays) = scan_gif(path)?;
        let mut starts = Vec::with_capacity(delays.len());
        let mut cursor = 0u64;
        for delay in &delays {
            starts.push(cursor);
            cursor = cursor.saturating_add(u64::from(*delay));
        }
        let mut source = GifSource {
            delays,
            starts,
            decoder: None,
            canvas: vec![0; width as usize * height as usize * 4],
            next: 0,
            previous: None,
        };
        // 打开时先解首帧，既验证像素流可读，也避免第一帧空白。
        let first = source.frame(path, width, height, 0)?;
        let duration_ms = source
            .delays
            .iter()
            .map(|delay| u64::from(*delay))
            .sum::<u64>();
        Ok(Self {
            format: VideoFormat::Gif,
            path: path.to_path_buf(),
            width: first.width,
            height: first.height,
            frame_count: source.delays.len().max(1),
            duration_ms: duration_ms.max(1),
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
        let duration_ms = if loop_duration > 0 {
            loop_duration
        } else {
            // 静态 WebP 没有动画时长：给一个可播放的默认时长。
            (frames as u64) * 1_000
        };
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
            duration_ms: duration_ms.max(1),
            first_frame: Some(first),
            source: Source::Webp(source),
        })
    }

    fn open_mp4(path: &Path) -> Result<Self, VideoError> {
        let file = File::open(path).map_err(VideoError::open)?;
        let length = file.metadata().map_err(VideoError::open)?.len();
        let reader =
            mp4::Mp4Reader::read_header(BufReader::new(file), length).map_err(VideoError::open)?;
        let (track_id, sample_count, width, height, track_duration, sps, pps) = {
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
            (
                *id,
                track.sample_count(),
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
            )
        };
        if sample_count == 0 || width == 0 || height == 0 {
            return Err(VideoError::decode("MP4 has no decodable samples"));
        }
        let duration_ms = (track_duration.as_secs_f64() * 1000.0).round().max(1.0) as u64;
        let source = Mp4Source {
            reader,
            track_id,
            sps,
            pps,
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
    fn reset(&mut self) -> Result<(), VideoError> {
        self.decoder = Some(openh264::decoder::Decoder::new().map_err(VideoError::decode)?);
        self.next = 0;
        self.last = None;
        Ok(())
    }

    fn frame(&mut self, index: usize) -> Result<Frame, VideoError> {
        if self.decoder.is_none() || index + 1 < self.next {
            self.reset()?;
        }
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
            if sample.is_sync || self.next == 0 {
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
    gif_starts: Vec<u64>,
}

impl ClipMeta {
    fn index_at(&self, position_ms: u64) -> usize {
        if self.frame_count <= 1 {
            return 0;
        }
        if !self.gif_starts.is_empty() {
            let index = self
                .gif_starts
                .partition_point(|start| *start <= position_ms)
                .saturating_sub(1);
            return index.min(self.gif_starts.len().saturating_sub(1));
        }
        let count = self.frame_count as u64;
        let per = (self.duration_ms / count.max(1)).max(1);
        ((position_ms / per) as usize).min(self.frame_count - 1)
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
    #[cfg(test)]
    thread_id: std::thread::ThreadId,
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
                    #[cfg(test)]
                    thread_id: std::thread::current().id(),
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

/// 播放状态：时间轴、播放/暂停、当前帧解码。窗口层负责纹理上传。
pub struct VideoPlayback {
    meta: ClipMeta,
    backend: DecoderBackend,
    position_ms: u64,
    playing: bool,
    frame_index: Option<usize>,
    requested_index: Option<usize>,
    request_id: u64,
    frame: Option<Frame>,
    error: Option<String>,
    last_update: Instant,
    /// 循环播放：录制预览反复播放直到保存/丢弃。
    looping: bool,
    #[cfg(test)]
    last_decode_thread: Option<std::thread::ThreadId>,
}

impl VideoPlayback {
    /// 同步打开与解码（确定性测试与无头校验路径）。
    pub fn open(path: &Path) -> Result<Self, VideoError> {
        let mut clip = VideoClip::open(path)?;
        let meta = clip.meta();
        let first = clip.take_first_frame();
        let has_first = first.is_some();
        let mut playback = Self {
            meta,
            backend: DecoderBackend::Sync(Box::new(clip)),
            position_ms: 0,
            playing: true,
            frame_index: has_first.then_some(0),
            requested_index: has_first.then_some(0),
            request_id: 0,
            frame: first,
            error: None,
            last_update: Instant::now(),
            looping: true,
            #[cfg(test)]
            last_decode_thread: None,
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
            playing: true,
            frame_index: has_first.then_some(0),
            requested_index: has_first.then_some(0),
            request_id: 0,
            frame: first,
            error: None,
            last_update: Instant::now(),
            looping: true,
            #[cfg(test)]
            last_decode_thread: None,
        };
        if !has_first {
            playback.request_frame(0);
        }
        Ok(playback)
    }

    pub fn duration_ms(&self) -> u64 {
        self.meta.duration_ms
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
        #[cfg(test)]
        {
            self.last_decode_thread = Some(decoded.thread_id);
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

    /// 推进时间轴；到末尾循环回 0。`now` 由视图传入，便于测试注入。
    pub fn advance(&mut self, now: Instant) {
        self.poll_decoded();
        let elapsed = now.saturating_duration_since(self.last_update);
        self.last_update = now;
        if !self.playing || self.error.is_some() {
            return;
        }
        let duration = self.meta.duration_ms.max(1);
        self.position_ms = self.position_ms.saturating_add(elapsed.as_millis() as u64);
        if self.position_ms >= duration {
            self.position_ms = if self.looping {
                self.position_ms % duration
            } else {
                duration.saturating_sub(1)
            };
            self.playing = self.looping;
        }
        let index = self.meta.index_at(self.position_ms);
        if self.requested_index != Some(index) && self.frame_index != Some(index) {
            self.request_frame(index);
        }
    }

    /// 跳到 0.0–1.0 的进度位置；暂停时只换帧。
    pub fn seek(&mut self, fraction: f32) {
        let fraction = fraction.clamp(0.0, 1.0);
        self.position_ms = (f64::from(fraction) * self.meta.duration_ms as f64).round() as u64;
        let index = self.meta.index_at(self.position_ms);
        self.request_frame(index);
        self.last_update = Instant::now();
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

/// 预览窗口里的播放面板：后台解码画面、播放/暂停、进度条与时间。
pub struct VideoView {
    playback: VideoPlayback,
    texture: Option<egui::TextureHandle>,
    texture_index: Option<usize>,
    label: String,
}

impl VideoView {
    pub fn open(path: &Path, label: impl Into<String>) -> Result<Self, VideoError> {
        Ok(Self {
            playback: VideoPlayback::open_async(path)?,
            texture: None,
            texture_index: None,
            label: label.into(),
        })
    }

    pub fn playback(&self) -> &VideoPlayback {
        &self.playback
    }

    pub fn playback_mut(&mut self) -> &mut VideoPlayback {
        &mut self.playback
    }

    /// 播放层每帧调用：收取后台解码帧、推进时间轴、画播放器卡片。返回是否仍需连续重绘。
    pub fn ui(&mut self, ui: &mut egui::Ui, now: Instant) -> bool {
        self.playback.advance(now);
        if let Some(index) = self.playback.frame_index {
            if self.texture_index != Some(index) {
                self.upload(ui.ctx(), index);
                self.texture_index = Some(index);
            }
        }
        let palette = Palette::from_ui(ui);
        let size = ui.available_size();
        let controls = 82.0;
        let image_height = (size.y - controls).clamp(96.0, 176.0);
        let mut toggle = false;

        EguiFrame::new()
            .fill(palette.bg)
            .stroke(Stroke::new(1.0, palette.line))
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
                            ui.label(
                                RichText::new(i18n::t("record.preview.loading"))
                                    .small()
                                    .color(palette.muted),
                            );
                        }
                    });
                });
            });

        ui.add_space(4.0);
        let mut progress = self.playback.progress();
        let slider = egui::Slider::new(&mut progress, 0.0..=1.0).show_value(false);
        let slider_response = ui
            .scope(|ui| {
                ui.spacing_mut().slider_width = ui.available_width();
                ui.add(slider)
            })
            .inner;
        ui.ctx().accesskit_node_builder(slider_response.id, |node| {
            node.set_label(i18n::t("record.bar.time_title"));
        });
        if slider_response.changed() {
            self.playback.seek(progress);
        }

        ui.horizontal(|ui| {
            let playing = self.playback.is_playing();
            let label = if playing {
                i18n::t("record.bar.pause")
            } else {
                i18n::t("record.bar.resume")
            };
            if design::action(ui, if playing { "pause" } else { "play" }, &label, true)
                .on_hover_text(i18n::t("record.bar.toggle_title"))
                .clicked()
            {
                toggle = true;
            }
            ui.label(
                RichText::new(format!(
                    "{} / {}",
                    format_time(self.playback.position_ms()),
                    format_time(self.playback.duration_ms())
                ))
                .font(FontId::monospace(12.5))
                .color(palette.ink),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                design::status_badge(ui, &self.label, BadgeTone::Accent);
            });
        });

        if toggle {
            self.playback.toggle_playing();
        }
        if let Some(error) = self.playback.error() {
            ui.label(RichText::new(error).small().color(palette.danger));
        }
        self.playback.is_playing() || self.playback.is_decoding()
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
