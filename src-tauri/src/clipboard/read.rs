//! R8/R5 剪贴板读取(ADR-9):图片优先,其次本地图片文件列表,再其次纯文本;空/不支持格式由调用方提示。
//!
//! - arboard 直接给出 RGBA 图片数据(Windows 上读注册的 PNG 格式与 CF_DIBV5);
//! - Windows 额外回退传统 CF_DIB 与 `CF_HDROP` (`FileList`) 本地图片文件列表;
//! - macOS 支持 `NSPasteboard` `NSURL` 图片文件列表;
//! - Linux 支持 X11 `text/uri-list` 与 `file://` URI 列表;
//! - 超 8K 本地图片按比例安全降采样,防止单张超大原图撑爆内存。

use std::path::{Path, PathBuf};

use arboard::Clipboard;

use crate::capture::buffer::{accept_buffer, Frame, RawBuffer};
use crate::i18n;

/// 本地图片文件贴图的单边分辨率安全上限（8K），超出时等比降采样。
pub const MAX_IMAGE_FILE_SIDE: u32 = 8192;
/// 本地图片文件读取字节上限（128 MiB），防止恶意/损坏巨型文件耗尽内存。
const MAX_IMAGE_FILE_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum ClipboardContent {
    Image(Frame),
    /// 从剪贴板文件列表/URI 解码得到的本地图片；`downsampled` 表示超出 8K 已安全降采样。
    ImageFile {
        frame: Frame,
        downsampled: bool,
    },
    Text(String),
    /// 剪贴板有内容,但既不是可解码图片也不是非空文本。
    Unsupported,
    /// 剪贴板为空(或只有空白文本)。
    Empty,
}

/// `Frame` 不实现 `PartialEq`(避免改动采集缓冲类型);判定/测试按像素比较。
impl PartialEq for ClipboardContent {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Image(left), Self::Image(right)) => {
                left.width == right.width
                    && left.height == right.height
                    && left.rgba == right.rgba
                    && left.scale == right.scale
            }
            (
                Self::ImageFile {
                    frame: left,
                    downsampled: ld,
                },
                Self::ImageFile {
                    frame: right,
                    downsampled: rd,
                },
            ) => {
                ld == rd
                    && left.width == right.width
                    && left.height == right.height
                    && left.rgba == right.rgba
                    && left.scale == right.scale
            }
            (Self::Text(left), Self::Text(right)) => left == right,
            (Self::Empty, Self::Empty) | (Self::Unsupported, Self::Unsupported) => true,
            _ => false,
        }
    }
}

/// 纯判定(可单测):图片优先于文本;空白文本按空处理,与「无文本」区分。
pub fn classify(image: Option<Frame>, text: Option<String>) -> ClipboardContent {
    if let Some(frame) = image.filter(is_valid_frame) {
        return ClipboardContent::Image(frame);
    }
    match text {
        Some(text) if !text.trim().is_empty() => ClipboardContent::Text(text),
        Some(_) => ClipboardContent::Empty,
        None => ClipboardContent::Unsupported,
    }
}

fn is_valid_frame(frame: &Frame) -> bool {
    frame.width > 0 && frame.height > 0 && !frame.rgba.is_empty()
}

/// 读取当前剪贴板内容;宿主不可用(无显示会话/被占用等)返回可展示文案。
pub fn read_content() -> Result<ClipboardContent, String> {
    let mut clipboard = Clipboard::new().map_err(|_| unavailable_message())?;
    let image = clipboard.get_image().ok().and_then(image_to_frame);
    let text = clipboard.get_text().ok();
    // 先释放 arboard 的剪贴板句柄,Windows 兜底再以同一把锁读取 CF_DIB / CF_HDROP。
    drop(clipboard);
    let image = image.or_else(platform_fallback_image);
    if let Some(frame) = image.filter(is_valid_frame) {
        return Ok(ClipboardContent::Image(frame));
    }
    if let Some((frame, downsampled)) = read_platform_image_file(text.as_deref()) {
        return Ok(ClipboardContent::ImageFile { frame, downsampled });
    }
    Ok(classify(None, text))
}

/// 判断扩展名是否为支持解码的常见静态图片格式（含 BMP、GIF 首帧与 TIFF，R10）。
pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "tif" | "tiff"
            )
        })
}

/// 读取并解码本地图片文件；超出 [`MAX_IMAGE_FILE_SIDE`] 时等比降采样并返回 `downsampled = true`。
pub fn load_image_file(path: &Path) -> Result<(Frame, bool), String> {
    if !is_supported_image_path(path) {
        return Err(i18n::t("clipboard.hint.unsupported"));
    }
    let meta = std::fs::metadata(path).map_err(|err| err.to_string())?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_FILE_BYTES {
        return Err(i18n::t("clipboard.hint.unsupported"));
    }
    let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
    decode_image_file_bytes(&bytes, path)
}

pub(crate) fn decode_image_file_bytes(bytes: &[u8], path: &Path) -> Result<(Frame, bool), String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (width, height, rgba) = if ext == "webp" {
        let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes))
            .map_err(|err| err.to_string())?;
        let (width, height) = decoder.dimensions();
        let has_alpha = decoder.has_alpha();
        let buf_size = decoder.output_buffer_size().ok_or_else(|| "webp size overflow".to_owned())?;
        let mut raw = vec![0u8; buf_size];
        decoder.read_image(&mut raw).map_err(|err| err.to_string())?;
        let rgba = if has_alpha {
            raw
        } else {
            let mut out = Vec::with_capacity((width as usize) * (height as usize) * 4);
            for chunk in raw.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        };
        (width, height, rgba)
    } else if ext == "gif" {
        decode_gif_first_frame(bytes)?
    } else if ext == "tif" || ext == "tiff" {
        decode_tiff(bytes)?
    } else {
        let decoded = image::load_from_memory(bytes)
            .map_err(|err| err.to_string())?
            .to_rgba8();
        let (width, height) = decoded.dimensions();
        (width, height, decoded.into_raw())
    };
    downsample_if_needed(width, height, rgba, MAX_IMAGE_FILE_SIDE)
}

/// 解码 GIF 首帧为完整画布 RGBA8（复用已锁定的 `gif` crate，零新依赖，R10）。
fn decode_gif_first_frame(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options
        .read_info(std::io::Cursor::new(bytes))
        .map_err(|err| err.to_string())?;
    let canvas_w = u32::from(decoder.width());
    let canvas_h = u32::from(decoder.height());
    if canvas_w == 0 || canvas_h == 0 {
        return Err("gif has zero dimensions".to_owned());
    }
    let frame = decoder
        .read_next_frame()
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "gif contains no frames".to_owned())?;
    let total = (canvas_w as usize)
        .checked_mul(canvas_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "gif size overflow".to_owned())?;
    let mut rgba = vec![0u8; total];
    let fx = usize::from(frame.left);
    let fy = usize::from(frame.top);
    let fw = usize::from(frame.width);
    let fh = usize::from(frame.height);
    for row in 0..fh {
        let dst_y = fy + row;
        if dst_y >= canvas_h as usize {
            break;
        }
        for col in 0..fw {
            let dst_x = fx + col;
            if dst_x >= canvas_w as usize {
                break;
            }
            let src_idx = (row * fw + col) * 4;
            let dst_idx = (dst_y * canvas_w as usize + dst_x) * 4;
            if src_idx + 4 <= frame.buffer.len() && dst_idx + 4 <= rgba.len() {
                rgba[dst_idx..dst_idx + 4].copy_from_slice(&frame.buffer[src_idx..src_idx + 4]);
            }
        }
    }
    Ok((canvas_w, canvas_h, rgba))
}

/// 纯 Rust 轻量基线 TIFF 解码器（零新增 Cargo.lock 依赖，R10）：
/// 支持 `II`/`MM` 字节序、未压缩(1)/PackBits(32773)/Deflate(8,32946)、水平差分预测器(Predictor=2)、
/// 8-bit 灰度(WhiteIsZero/BlackIsZero)/灰度+Alpha/RGB/RGBA/调色板(ColorMap)。
fn decode_tiff(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.len() < 8 {
        return Err("tiff header truncated".to_owned());
    }
    let little = match &bytes[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Err("invalid tiff byte order".to_owned()),
    };
    let rd_u16 = |off: usize| -> Result<u16, String> {
        let slice = bytes
            .get(off..off + 2)
            .ok_or_else(|| "tiff read out of bounds".to_owned())?;
        let arr: [u8; 2] = slice.try_into().map_err(|_| "tiff u16".to_owned())?;
        Ok(if little {
            u16::from_le_bytes(arr)
        } else {
            u16::from_be_bytes(arr)
        })
    };
    let rd_u32 = |off: usize| -> Result<u32, String> {
        let slice = bytes
            .get(off..off + 4)
            .ok_or_else(|| "tiff read out of bounds".to_owned())?;
        let arr: [u8; 4] = slice.try_into().map_err(|_| "tiff u32".to_owned())?;
        Ok(if little {
            u32::from_le_bytes(arr)
        } else {
            u32::from_be_bytes(arr)
        })
    };
    if rd_u16(2)? != 42 {
        return Err("invalid tiff magic".to_owned());
    }
    let ifd_offset = rd_u32(4)? as usize;
    let entry_count = rd_u16(ifd_offset)? as usize;
    let entries_start = ifd_offset
        .checked_add(2)
        .ok_or_else(|| "tiff ifd overflow".to_owned())?;

    let read_tag_u32s = |field_type: u16, count: usize, val_off: usize| -> Result<Vec<u32>, String> {
        let elem_size = match field_type {
            1 => 1usize, // BYTE
            3 => 2usize, // SHORT
            4 => 4usize, // LONG
            _ => return Err("unsupported tiff tag type".to_owned()),
        };
        let total_bytes = count
            .checked_mul(elem_size)
            .ok_or_else(|| "tiff tag size overflow".to_owned())?;
        let data_off = if total_bytes <= 4 {
            val_off
        } else {
            rd_u32(val_off)? as usize
        };
        if data_off
            .checked_add(total_bytes)
            .is_none_or(|end| end > bytes.len())
        {
            return Err("tiff tag payload out of bounds".to_owned());
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let p = data_off + i * elem_size;
            let v = match field_type {
                1 => u32::from(bytes[p]),
                3 => u32::from(rd_u16(p)?),
                4 => rd_u32(p)?,
                _ => unreachable!(),
            };
            out.push(v);
        }
        Ok(out)
    };

    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut bits_per_sample: Vec<u32> = Vec::new();
    let mut compression: u32 = 1;
    let mut photometric: Option<u32> = None;
    let mut strip_offsets: Vec<u32> = Vec::new();
    let mut samples_per_pixel: u32 = 1;
    let mut rows_per_strip: Option<u32> = None;
    let mut strip_byte_counts: Vec<u32> = Vec::new();
    let mut planar_config: u32 = 1;
    let mut predictor: u32 = 1;
    let mut color_map: Vec<u16> = Vec::new();
    let mut extra_samples: Vec<u32> = Vec::new();

    for i in 0..entry_count {
        let off = entries_start
            .checked_add(i * 12)
            .ok_or_else(|| "tiff entry overflow".to_owned())?;
        if off + 12 > bytes.len() {
            return Err("tiff entry truncated".to_owned());
        }
        let tag = rd_u16(off)?;
        let field_type = rd_u16(off + 2)?;
        let count = rd_u32(off + 4)? as usize;
        let val_off = off + 8;
        match tag {
            256 => width = read_tag_u32s(field_type, count, val_off)?.into_iter().next(),
            257 => height = read_tag_u32s(field_type, count, val_off)?.into_iter().next(),
            258 => bits_per_sample = read_tag_u32s(field_type, count, val_off)?,
            259 => {
                if let Some(v) = read_tag_u32s(field_type, count, val_off)?.into_iter().next() {
                    compression = v;
                }
            }
            262 => photometric = read_tag_u32s(field_type, count, val_off)?.into_iter().next(),
            273 => strip_offsets = read_tag_u32s(field_type, count, val_off)?,
            277 => {
                if let Some(v) = read_tag_u32s(field_type, count, val_off)?.into_iter().next() {
                    samples_per_pixel = v;
                }
            }
            278 => rows_per_strip = read_tag_u32s(field_type, count, val_off)?.into_iter().next(),
            279 => strip_byte_counts = read_tag_u32s(field_type, count, val_off)?,
            284 => {
                if let Some(v) = read_tag_u32s(field_type, count, val_off)?.into_iter().next() {
                    planar_config = v;
                }
            }
            317 => {
                if let Some(v) = read_tag_u32s(field_type, count, val_off)?.into_iter().next() {
                    predictor = v;
                }
            }
            320 => {
                color_map = read_tag_u32s(field_type, count, val_off)?
                    .into_iter()
                    .map(|v| v as u16)
                    .collect();
            }
            338 => extra_samples = read_tag_u32s(field_type, count, val_off)?,
            _ => {}
        }
    }

    let width = width.filter(|&w| w > 0).ok_or_else(|| "tiff missing width".to_owned())?;
    let height = height.filter(|&h| h > 0).ok_or_else(|| "tiff missing height".to_owned())?;
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "tiff dimensions overflow".to_owned())?;
    if pixels > 256 * 1024 * 1024 {
        return Err("tiff image too large".to_owned());
    }
    if planar_config != 1 {
        return Err("unsupported tiff planar configuration".to_owned());
    }
    if !bits_per_sample.is_empty() && !bits_per_sample.iter().all(|&b| b == 8) {
        return Err("unsupported tiff bits per sample".to_owned());
    }
    let spp = samples_per_pixel as usize;
    if !matches!(spp, 1..=4) {
        return Err("unsupported tiff samples per pixel".to_owned());
    }
    let photo = photometric.unwrap_or(if spp >= 3 { 2 } else { 1 });
    if !matches!(photo, 0..=3) {
        return Err("unsupported tiff photometric interpretation".to_owned());
    }
    if photo == 3 && (spp != 1 || color_map.len() < 768) {
        return Err("invalid tiff palette".to_owned());
    }
    if strip_offsets.is_empty() || strip_offsets.len() != strip_byte_counts.len() {
        return Err("invalid tiff strip table".to_owned());
    }
    let rows_per_strip = rows_per_strip.unwrap_or(height).max(1) as usize;
    let row_bytes = (width as usize)
        .checked_mul(spp)
        .ok_or_else(|| "tiff row overflow".to_owned())?;
    let raw_len = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| "tiff buffer overflow".to_owned())?;
    let mut raw = Vec::with_capacity(raw_len);

    let mut rows_remaining = height as usize;
    for (&off_u32, &cnt_u32) in strip_offsets.iter().zip(strip_byte_counts.iter()) {
        if rows_remaining == 0 {
            break;
        }
        let strip_rows = rows_remaining.min(rows_per_strip);
        let expected = strip_rows
            .checked_mul(row_bytes)
            .ok_or_else(|| "tiff strip size overflow".to_owned())?;
        let off = off_u32 as usize;
        let cnt = cnt_u32 as usize;
        let src = bytes
            .get(off..off.saturating_add(cnt))
            .ok_or_else(|| "tiff strip out of bounds".to_owned())?;
        let mut strip_data = match compression {
            1 => {
                if src.len() < expected {
                    return Err("tiff uncompressed strip truncated".to_owned());
                }
                src[..expected].to_vec()
            }
            32773 => decode_packbits(src, expected)?,
            8 | 32946 => inflate_zlib(src, expected)?,
            _ => return Err("unsupported tiff compression".to_owned()),
        };
        if strip_data.len() < expected {
            return Err("tiff decoded strip shorter than expected".to_owned());
        }
        strip_data.truncate(expected);
        if predictor == 2 {
            for r in 0..strip_rows {
                let row = &mut strip_data[r * row_bytes..(r + 1) * row_bytes];
                for i in spp..row_bytes {
                    row[i] = row[i].wrapping_add(row[i - spp]);
                }
            }
        }
        raw.extend_from_slice(&strip_data);
        rows_remaining -= strip_rows;
    }

    if raw.len() != raw_len {
        return Err("tiff pixel count mismatch".to_owned());
    }

    let mut rgba = Vec::with_capacity(pixels * 4);
    match photo {
        0 | 1 => {
            let invert = photo == 0;
            match spp {
                1 => {
                    for &g in &raw {
                        let v = if invert { 255 - g } else { g };
                        rgba.extend_from_slice(&[v, v, v, 255]);
                    }
                }
                2 => {
                    for px in raw.chunks_exact(2) {
                        let v = if invert { 255 - px[0] } else { px[0] };
                        rgba.extend_from_slice(&[v, v, v, px[1]]);
                    }
                }
                _ => return Err("unsupported grayscale samples per pixel".to_owned()),
            }
        }
        2 => match spp {
            3 => {
                for px in raw.chunks_exact(3) {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
            4 => {
                rgba.extend_from_slice(&raw);
            }
            _ => return Err("unsupported rgb samples per pixel".to_owned()),
        },
        3 => {
            let entries = color_map.len() / 3;
            for &idx in &raw {
                let i = usize::from(idx);
                if i >= entries {
                    return Err("tiff palette index out of bounds".to_owned());
                }
                let r = (color_map[i] >> 8) as u8;
                let g = (color_map[entries + i] >> 8) as u8;
                let b = (color_map[entries * 2 + i] >> 8) as u8;
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        _ => unreachable!(),
    }

    if extra_samples.first() == Some(&1) {
        crate::capture::buffer::unpremultiply_rgba(&mut rgba);
    }

    Ok((width, height, rgba))
}

/// TIFF PackBits (RLE) 解码。
fn decode_packbits(src: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(max_out);
    let mut i = 0usize;
    while i < src.len() && out.len() < max_out {
        let header = src[i] as i8;
        i += 1;
        if header >= 0 {
            let count = (header as usize) + 1;
            let end = i
                .checked_add(count)
                .filter(|&e| e <= src.len())
                .ok_or_else(|| "packbits literal out of bounds".to_owned())?;
            let take = count.min(max_out - out.len());
            out.extend_from_slice(&src[i..i + take]);
            i = end;
        } else if header != -128 {
            let count = (1i16 - i16::from(header)) as usize;
            let &byte = src
                .get(i)
                .ok_or_else(|| "packbits run byte missing".to_owned())?;
            i += 1;
            let take = count.min(max_out - out.len());
            out.resize(out.len() + take, byte);
        }
    }
    Ok(out)
}

/// 纯 Rust RFC 1950/1951 Zlib/Deflate 解压器（仅供 TIFF Deflate 条带使用，带输出上限防膨胀）。
fn inflate_zlib(src: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    if src.len() < 2 {
        return Err("zlib stream truncated".to_owned());
    }
    let cmf = src[0];
    let flg = src[1];
    if (cmf & 0x0F) != 8 || (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0 {
        return Err("invalid zlib header".to_owned());
    }
    let start = if (flg & 0x20) != 0 { 6 } else { 2 };
    if start > src.len() {
        return Err("zlib dictionary header truncated".to_owned());
    }
    inflate_deflate(&src[start..], max_out)
}

struct BitReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    buf: u32,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            buf: 0,
            bits: 0,
        }
    }

    fn read_bits(&mut self, count: u32) -> Result<u32, String> {
        while self.bits < count {
            let &b = self
                .bytes
                .get(self.pos)
                .ok_or_else(|| "deflate unexpected eof".to_owned())?;
            self.pos += 1;
            self.buf |= u32::from(b) << self.bits;
            self.bits += 8;
        }
        let mask = if count == 32 {
            u32::MAX
        } else {
            (1u32 << count) - 1
        };
        let val = self.buf & mask;
        self.buf >>= count;
        self.bits -= count;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let rem = self.bits % 8;
        self.buf >>= rem;
        self.bits -= rem;
    }

    fn read_u16_le(&mut self) -> Result<u16, String> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }
}

struct HuffmanTree {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffmanTree {
    fn from_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len > 15 {
                return Err("deflate code length > 15".to_owned());
            }
            if len > 0 {
                counts[usize::from(len)] = counts[usize::from(len)]
                    .checked_add(1)
                    .ok_or_else(|| "deflate code count overflow".to_owned())?;
            }
        }
        let mut offsets = [0usize; 16];
        let mut total = 0usize;
        for bits in 1..16 {
            offsets[bits] = total;
            total += usize::from(counts[bits]);
        }
        let mut symbols = vec![0u16; total];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[usize::from(len)];
                symbols[idx] = sym as u16;
                offsets[usize::from(len)] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, String> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0usize;
        for len in 1..16 {
            code |= reader.read_bits(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                return self
                    .symbols
                    .get(index + (code - first) as usize)
                    .copied()
                    .ok_or_else(|| "deflate invalid huffman symbol".to_owned());
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("deflate huffman code not found".to_owned())
    }
}

fn inflate_deflate(src: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u32; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u32; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut reader = BitReader::new(src);
    let mut out = Vec::with_capacity(max_out.min(65536));

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                reader.align_byte();
                let len = usize::from(reader.read_u16_le()?);
                let nlen = usize::from(reader.read_u16_le()?);
                if (len ^ 0xFFFF) != nlen {
                    return Err("deflate stored block length mismatch".to_owned());
                }
                if out.len().saturating_add(len) > max_out {
                    return Err("deflate output exceeds limit".to_owned());
                }
                for _ in 0..len {
                    out.push(reader.read_bits(8)? as u8);
                }
            }
            1 | 2 => {
                let (lit_tree, dist_tree) = if btype == 1 {
                    let mut lit_lens = [0u8; 288];
                    lit_lens[..=143].fill(8);
                    lit_lens[144..=255].fill(9);
                    lit_lens[256..=279].fill(7);
                    lit_lens[280..=287].fill(8);
                    let dist_lens = [5u8; 32];
                    (
                        HuffmanTree::from_lengths(&lit_lens)?,
                        HuffmanTree::from_lengths(&dist_lens)?,
                    )
                } else {
                    let hlit = reader.read_bits(5)? as usize + 257;
                    let hdist = reader.read_bits(5)? as usize + 1;
                    let hclen = reader.read_bits(4)? as usize + 4;
                    let mut cl_lens = [0u8; 19];
                    for &idx in CL_ORDER.iter().take(hclen) {
                        cl_lens[idx] = reader.read_bits(3)? as u8;
                    }
                    let cl_tree = HuffmanTree::from_lengths(&cl_lens)?;
                    let total_codes = hlit + hdist;
                    let mut lens = Vec::with_capacity(total_codes);
                    while lens.len() < total_codes {
                        let sym = cl_tree.decode(&mut reader)?;
                        match sym {
                            0..=15 => lens.push(sym as u8),
                            16 => {
                                let &prev = lens
                                    .last()
                                    .ok_or_else(|| "deflate repeat with no prev".to_owned())?;
                                let repeat = reader.read_bits(2)? as usize + 3;
                                lens.resize((lens.len() + repeat).min(total_codes), prev);
                            }
                            17 => {
                                let repeat = reader.read_bits(3)? as usize + 3;
                                lens.resize((lens.len() + repeat).min(total_codes), 0);
                            }
                            18 => {
                                let repeat = reader.read_bits(7)? as usize + 11;
                                lens.resize((lens.len() + repeat).min(total_codes), 0);
                            }
                            _ => return Err("deflate invalid code length symbol".to_owned()),
                        }
                    }
                    (
                        HuffmanTree::from_lengths(&lens[..hlit])?,
                        HuffmanTree::from_lengths(&lens[hlit..hlit + hdist])?,
                    )
                };

                loop {
                    let sym = lit_tree.decode(&mut reader)?;
                    if sym < 256 {
                        if out.len() >= max_out {
                            return Err("deflate output exceeds limit".to_owned());
                        }
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let len_idx = usize::from(sym - 257);
                        if len_idx >= LEN_BASE.len() {
                            return Err("deflate invalid length symbol".to_owned());
                        }
                        let length = usize::from(LEN_BASE[len_idx])
                            + reader.read_bits(LEN_EXTRA[len_idx])? as usize;
                        let dist_sym = usize::from(dist_tree.decode(&mut reader)?);
                        if dist_sym >= DIST_BASE.len() {
                            return Err("deflate invalid distance symbol".to_owned());
                        }
                        let dist = usize::from(DIST_BASE[dist_sym])
                            + reader.read_bits(DIST_EXTRA[dist_sym])? as usize;
                        if dist == 0 || dist > out.len() {
                            return Err("deflate invalid backreference".to_owned());
                        }
                        if out.len().saturating_add(length) > max_out {
                            return Err("deflate output exceeds limit".to_owned());
                        }
                        for _ in 0..length {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    }
                }
            }
            _ => return Err("deflate invalid block type".to_owned()),
        }
        if bfinal != 0 {
            break;
        }
    }
    Ok(out)
}

/// 若宽高任一边超出 `max_side`，按比例安全降采样。
pub(crate) fn downsample_if_needed(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    max_side: u32,
) -> Result<(Frame, bool), String> {
    if width == 0 || height == 0 || max_side == 0 {
        return Err(i18n::t("clipboard.hint.unsupported"));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| i18n::t("clipboard.hint.unsupported"))?;
    if rgba.len() != expected {
        return Err(i18n::t("clipboard.hint.unsupported"));
    }
    let max_dim = width.max(height);
    if max_dim <= max_side {
        let frame = accept_buffer(RawBuffer::ready(width, height, rgba))
            .map_err(|err| err.user_message())?;
        return Ok((frame, false));
    }
    let ratio = f64::from(max_side) / f64::from(max_dim);
    let target_w = ((f64::from(width) * ratio).round() as u32).clamp(1, max_side);
    let target_h = ((f64::from(height) * ratio).round() as u32).clamp(1, max_side);
    let img = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| i18n::t("clipboard.hint.unsupported"))?;
    let resized = image::imageops::resize(
        &img,
        target_w,
        target_h,
        image::imageops::FilterType::Triangle,
    );
    let frame = accept_buffer(RawBuffer::ready(target_w, target_h, resized.into_raw()))
        .map_err(|err| err.user_message())?;
    Ok((frame, true))
}

/// 从 `text/uri-list` 或换行分隔的 `file://` URI 文本中解析本地文件路径列表。
pub(crate) fn parse_file_uri_paths(text: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("file://") {
            if let Some(path) = decode_file_uri_body(rest) {
                paths.push(path);
            }
        }
    }
    paths
}

fn decode_file_uri_body(rest: &str) -> Option<PathBuf> {
    let path_part = if let Some(after_localhost) = rest.strip_prefix("localhost/") {
        format!("/{after_localhost}")
    } else if rest.starts_with('/') {
        rest.to_owned()
    } else {
        return None;
    };
    let decoded = percent_decode(&path_part)?;
    // Windows 形式 `file:///C:/foo/bar.png` 去掉前导 `/`
    #[cfg(windows)]
    let normalized = {
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
            &decoded[1..]
        } else {
            decoded.as_str()
        }
    };
    #[cfg(not(windows))]
    let normalized = decoded.as_str();
    Some(PathBuf::from(normalized))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)? as u8;
            let lo = (bytes[i + 2] as char).to_digit(16)? as u8;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn read_platform_image_file(clipboard_text: Option<&str>) -> Option<(Frame, bool)> {
    let mut paths = platform_clipboard_file_paths();
    if paths.is_empty() {
        if let Some(text) = clipboard_text {
            paths = parse_file_uri_paths(text);
        }
    }
    for path in paths {
        if is_supported_image_path(&path) {
            if let Ok(loaded) = load_image_file(&path) {
                return Some(loaded);
            }
        }
    }
    None
}

#[cfg(windows)]
fn platform_clipboard_file_paths() -> Vec<PathBuf> {
    use clipboard_win::{formats, get_clipboard};
    let Ok(list) = get_clipboard::<Vec<String>, _>(formats::FileList) else {
        return Vec::new();
    };
    list.into_iter().map(PathBuf::from).collect()
}

#[cfg(target_os = "macos")]
fn platform_clipboard_file_paths() -> Vec<PathBuf> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL};
    use objc2_foundation::NSURL;

    let pasteboard = NSPasteboard::generalPasteboard();
    let Some(items) = pasteboard.pasteboardItems() else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for item in items.iter() {
        // SAFETY: `NSPasteboardTypeFileURL` 是 AppKit 导出的全局常量 NSString。
        let file_url_type = unsafe { NSPasteboardTypeFileURL };
        let Some(url_str) = item.stringForType(file_url_type) else {
            continue;
        };
        let Some(url) = NSURL::URLWithString(&url_str) else {
            continue;
        };
        if let Some(path) = url
            .filePathURL()
            .and_then(|resolved| resolved.path())
            .or_else(|| url.path())
        {
            paths.push(PathBuf::from(path.to_string()));
        }
    }
    paths
}

#[cfg(target_os = "linux")]
fn platform_clipboard_file_paths() -> Vec<PathBuf> {
    // X11 下尝试读取 CLIPBOARD 的 text/uri-list；Wayland 或无 DISPLAY 时回退文本 URI 解析。
    if std::env::var_os("DISPLAY").is_none() {
        return Vec::new();
    }
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as XprotoExt};
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return Vec::new();
    };
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return Vec::new();
    };
    let intern = |name: &[u8]| -> Option<u32> {
        conn.intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
            .filter(|a| *a != 0)
    };
    let (Some(clipboard), Some(uri_list), Some(prop)) = (
        intern(b"CLIPBOARD"),
        intern(b"text/uri-list"),
        intern(b"CROPMARK_URI_LIST"),
    ) else {
        return Vec::new();
    };
    let Ok(win) = conn.generate_id() else {
        return Vec::new();
    };
    if conn
        .create_window(
            0,
            win,
            screen.root,
            0,
            0,
            1,
            1,
            0,
            xproto::WindowClass::INPUT_ONLY,
            0,
            &xproto::CreateWindowAux::new(),
        )
        .is_err()
    {
        return Vec::new();
    }
    let _ = conn.convert_selection(win, clipboard, uri_list, prop, x11rb::CURRENT_TIME);
    let _ = conn.flush();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(120);
    let mut paths = Vec::new();
    while std::time::Instant::now() < deadline {
        if let Ok(Some(x11rb::protocol::Event::SelectionNotify(ev))) = conn.poll_for_event() {
            if ev.property != u32::from(AtomEnum::NONE) {
                if let Ok(cookie) = conn.get_property(true, win, prop, AtomEnum::ANY, 0, 65536) {
                    if let Ok(reply) = cookie.reply() {
                        if let Ok(text) = std::str::from_utf8(&reply.value) {
                            paths = parse_file_uri_paths(text);
                        }
                    }
                }
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let _ = conn.destroy_window(win);
    let _ = conn.flush();
    paths
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn platform_clipboard_file_paths() -> Vec<PathBuf> {
    Vec::new()
}

fn image_to_frame(image: arboard::ImageData<'_>) -> Option<Frame> {
    let width = u32::try_from(image.width).ok()?;
    let height = u32::try_from(image.height).ok()?;
    accept_buffer(RawBuffer::ready(width, height, image.bytes.into_owned())).ok()
}

fn unavailable_message() -> String {
    #[cfg(target_os = "linux")]
    {
        if wayland_session() {
            return i18n::t("clipboard.hint.wayland");
        }
    }
    i18n::t("clipboard.hint.unavailable")
}

#[cfg(target_os = "linux")]
fn wayland_session() -> bool {
    std::env::var("WAYLAND_DISPLAY")
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
        || std::env::var("XDG_SESSION_TYPE")
            .map(|value| value.trim().eq_ignore_ascii_case("wayland"))
            .unwrap_or(false)
}

/// Windows 兜底:arboard 只读 PNG 注册格式与 CF_DIBV5,传统应用常常只提供
/// CF_DIB(40 字节 BITMAPINFOHEADER);此处按同一剪贴板锁读取并自行解码。
#[cfg(windows)]
fn platform_fallback_image() -> Option<Frame> {
    use clipboard_win::formats;
    let _clipboard = clipboard_win::Clipboard::new().ok()?;
    if !clipboard_win::raw::is_format_avail(formats::CF_DIB) {
        return None;
    }
    let mut data = Vec::new();
    clipboard_win::raw::get_vec(formats::CF_DIB, &mut data).ok()?;
    parse_dib_rgba(&data)
}

#[cfg(not(windows))]
fn platform_fallback_image() -> Option<Frame> {
    None
}

/// 把 CF_DIB 缓冲区(header + 像素)解码为 RGBA。支持 24/32bpp、
/// BI_RGB 与 BI_BITFIELDS、正/负高度(下/上对齐);其余形态返回 None。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_dib_rgba(bytes: &[u8]) -> Option<Frame> {
    if bytes.len() < 40 {
        return None;
    }
    let header_size = read_u32(bytes, 0)? as usize;
    if header_size < 40 || header_size > bytes.len() {
        return None;
    }
    let width = read_i32(bytes, 4)?;
    let height = read_i32(bytes, 8)?;
    let planes = read_u16(bytes, 12)?;
    let bit_count = read_u16(bytes, 14)?;
    let compression = read_u32(bytes, 16)?;
    if planes != 1 || width <= 0 || height == 0 {
        return None;
    }
    if !matches!(bit_count, 24 | 32) || !matches!(compression, 0 | 3) {
        return None;
    }
    let (red_mask, green_mask, blue_mask, alpha_mask) = if compression == 3 {
        if header_size < 52 {
            return None;
        }
        (
            read_u32(bytes, 40)?,
            read_u32(bytes, 44)?,
            read_u32(bytes, 48)?,
            if header_size >= 56 {
                read_u32(bytes, 52)?
            } else {
                0
            },
        )
    } else {
        // BI_RGB:24bpp 为 BGR;32bpp 的高字节按规范未定义,不当作 alpha。
        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0)
    };
    if red_mask == 0 || green_mask == 0 || blue_mask == 0 {
        return None;
    }
    let width = width as usize;
    let height = height.unsigned_abs() as usize;
    let top_down = height_is_top_down(read_i32(bytes, 8)?);
    let bytes_per_pixel = bit_count as usize / 8;
    let stride = (width * bit_count as usize).div_ceil(32) * 4;
    let data_offset = header_size;
    let needed = data_offset.checked_add(stride.checked_mul(height)?)?;
    if bytes.len() < needed {
        return None;
    }
    let mut rgba = vec![0u8; width.checked_mul(height)?.checked_mul(4)?];
    for row in 0..height {
        let source_row = data_offset + row * stride;
        let target_row = if top_down { row } else { height - 1 - row };
        for column in 0..width {
            let source = source_row + column * bytes_per_pixel;
            let value = match bit_count {
                24 => u32::from_le_bytes([bytes[source], bytes[source + 1], bytes[source + 2], 0]),
                _ => u32::from_le_bytes([
                    bytes[source],
                    bytes[source + 1],
                    bytes[source + 2],
                    bytes[source + 3],
                ]),
            };
            let target = (target_row * width + column) * 4;
            rgba[target] = mask_channel(value, red_mask);
            rgba[target + 1] = mask_channel(value, green_mask);
            rgba[target + 2] = mask_channel(value, blue_mask);
            rgba[target + 3] = if alpha_mask == 0 {
                255
            } else {
                mask_channel(value, alpha_mask)
            };
        }
    }
    Some(Frame {
        width: width as u32,
        height: height as u32,
        rgba,
        scale: 1.0,
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn height_is_top_down(height: i32) -> bool {
    height < 0
}

#[cfg_attr(not(windows), allow(dead_code))]
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

/// 位域通道取 8bit:按 mask 的位移与位宽缩放,标准 24/32bpp 掩码得到原值。
#[cfg_attr(not(windows), allow(dead_code))]
fn mask_channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let raw = u64::from((value & mask) >> shift);
    let max = if bits >= 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << bits) - 1
    };
    ((raw * 255 + max / 2) / max) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, rgba: Vec<u8>) -> Frame {
        Frame { width, height, rgba, scale: 1.0 }
    }

    fn dib_32(width: i32, height: i32, pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut bytes = vec![0u8; 40];
        bytes[0..4].copy_from_slice(&40u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&width.to_le_bytes());
        bytes[8..12].copy_from_slice(&height.to_le_bytes());
        bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
        bytes[14..16].copy_from_slice(&32u16.to_le_bytes());
        for pixel in pixels {
            bytes.extend_from_slice(pixel);
        }
        bytes
    }

    #[test]
    fn clipboard_content_classification_dib_downsample_and_file_uri() {
        let img = frame(1, 1, vec![1, 2, 3, 4]);
        assert_eq!(classify(Some(img.clone()), Some("hello".into())), ClipboardContent::Image(img));
        assert_eq!(classify(None, Some("hello\nworld".into())), ClipboardContent::Text("hello\nworld".into()));
        assert_eq!(classify(None, Some("  \n\t".into())), ClipboardContent::Empty);
        assert_eq!(classify(None, None), ClipboardContent::Unsupported);
        assert_eq!(classify(Some(frame(0, 0, Vec::new())), None), ClipboardContent::Unsupported);

        // 32bpp bottom-up / top-down DIB、24bpp 行填充、以及非法/截断头拒绝
        let dib = dib_32(2, 2, &[[255, 0, 0, 0], [255, 255, 255, 0], [0, 0, 255, 0], [0, 255, 0, 0]]);
        let decoded = parse_dib_rgba(&dib).expect("valid DIB");
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(&decoded.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.rgba[8..12], &[0, 0, 255, 255]);
        let top_down = parse_dib_rgba(&dib_32(1, -2, &[[255, 0, 0, 0], [0, 255, 0, 0]])).unwrap();
        assert_eq!(&top_down.rgba[0..4], &[0, 0, 255, 255]);
        assert!(parse_dib_rgba(&[]).is_none());
        assert!(parse_dib_rgba(&dib[..44]).is_none());
        assert_eq!(mask_channel(0x1F, 0x1F), 255);

        let (small, downsampled) = downsample_if_needed(40, 20, vec![100u8; 40 * 20 * 4], 64).unwrap();
        assert!(!downsampled && (small.width, small.height) == (40, 20));
        let (capped, downsampled) = downsample_if_needed(200, 100, vec![200u8; 200 * 100 * 4], 100).unwrap();
        assert!(downsampled && (capped.width, capped.height) == (100, 50));

        let dir = tempfile::tempdir().unwrap();
        let src = frame(3, 2, vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255]);
        let png_path = dir.path().join("sample.png");
        std::fs::write(&png_path, crate::capture::buffer::encode_png(&src).unwrap()).unwrap();
        let (loaded, ds) = load_image_file(&png_path).unwrap();
        assert!(!ds && loaded.rgba == src.rgba);
        let txt_path = dir.path().join("notes.txt");
        std::fs::write(&txt_path, b"hello").unwrap();
        assert!(load_image_file(&txt_path).is_err());

        let paths = parse_file_uri_paths("# comment\nfile:///tmp/my%20shot.png\nhttps://example.com/a.png\n");
        assert_eq!(paths.len(), 1);
        assert!(paths[0].to_string_lossy().ends_with("my shot.png"));
    }

    #[allow(clippy::too_many_arguments)]
    fn build_tiff(
        little: bool,
        width: u32,
        height: u32,
        compression: u16,
        photometric: u16,
        spp: u16,
        predictor: u16,
        strip: &[u8],
        palette: Option<&[u16]>,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(if little { b"II" } else { b"MM" });
        let push_u16 = |buf: &mut Vec<u8>, v: u16| {
            buf.extend_from_slice(&if little { v.to_le_bytes() } else { v.to_be_bytes() });
        };
        let push_u32 = |buf: &mut Vec<u8>, v: u32| {
            buf.extend_from_slice(&if little { v.to_le_bytes() } else { v.to_be_bytes() });
        };
        push_u16(&mut out, 42);
        push_u32(&mut out, 8); // IFD at offset 8

        let mut tags: Vec<(u16, u16, u32, Vec<u8>)> = Vec::new();
        let make_u16 = |v: u16| if little { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
        let make_u32 = |v: u32| if little { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
        tags.push((256, 4, 1, make_u32(width)));
        tags.push((257, 4, 1, make_u32(height)));
        let mut bps = Vec::new();
        for _ in 0..spp {
            bps.extend_from_slice(&make_u16(8));
        }
        tags.push((258, 3, u32::from(spp), bps));
        tags.push((259, 3, 1, make_u16(compression)));
        tags.push((262, 3, 1, make_u16(photometric)));
        tags.push((273, 4, 1, make_u32(0))); // placeholder strip offset
        tags.push((277, 3, 1, make_u16(spp)));
        tags.push((278, 4, 1, make_u32(height)));
        tags.push((279, 4, 1, make_u32(strip.len() as u32)));
        tags.push((317, 3, 1, make_u16(predictor)));
        if let Some(pal) = palette {
            let mut pal_bytes = Vec::with_capacity(pal.len() * 2);
            for &v in pal {
                pal_bytes.extend_from_slice(&make_u16(v));
            }
            tags.push((320, 3, pal.len() as u32, pal_bytes));
        }
        tags.sort_by_key(|(t, _, _, _)| *t);

        let ifd_size = 2 + tags.len() * 12 + 4;
        let mut payload_offset = 8 + ifd_size;
        let mut extra_payload = Vec::new();
        let mut resolved_tags = Vec::new();
        let mut strip_offset_pos = 0usize;

        push_u16(&mut out, tags.len() as u16);
        for (tag, ty, count, data) in tags {
            push_u16(&mut out, tag);
            push_u16(&mut out, ty);
            push_u32(&mut out, count);
            if tag == 273 {
                strip_offset_pos = out.len();
                push_u32(&mut out, 0);
            } else if data.len() <= 4 {
                out.extend_from_slice(&data);
                out.resize(out.len() + (4 - data.len()), 0);
            } else {
                push_u32(&mut out, payload_offset as u32);
                payload_offset += data.len();
                extra_payload.extend_from_slice(&data);
            }
            resolved_tags.push(tag);
        }
        let _ = resolved_tags;
        push_u32(&mut out, 0); // next IFD = 0
        out.extend_from_slice(&extra_payload);
        let strip_off = out.len() as u32;
        let off_bytes = if little {
            strip_off.to_le_bytes()
        } else {
            strip_off.to_be_bytes()
        };
        out[strip_offset_pos..strip_offset_pos + 4].copy_from_slice(&off_bytes);
        out.extend_from_slice(strip);
        out
    }

    #[test]
    fn clipboard_read_supports_bmp_gif_first_frame_and_tiff_variants() {
        let dir = tempfile::tempdir().unwrap();

        // 1. BMP roundtrip via image::codecs::bmp
        let bmp_path = dir.path().join("sample.bmp");
        let img = image::RgbaImage::from_raw(
            2,
            2,
            vec![
                200, 10, 20, 255, 30, 210, 40, 255, 50, 60, 220, 255, 250, 240, 10, 255,
            ],
        )
        .unwrap();
        img.save(&bmp_path).unwrap();
        assert!(is_supported_image_path(&bmp_path));
        let (loaded_bmp, ds) = load_image_file(&bmp_path).expect("load bmp");
        assert!(!ds && (loaded_bmp.width, loaded_bmp.height) == (2, 2));
        assert_eq!(&loaded_bmp.rgba[0..4], &[200, 10, 20, 255]);

        // 2. Multi-frame GIF decodes first frame
        let gif_path = dir.path().join("anim.gif");
        {
            let mut buf = Vec::new();
            let palette = [255, 0, 0, 0, 255, 0];
            let mut enc = gif::Encoder::new(&mut buf, 2, 2, &palette).unwrap();
            let f1 = gif::Frame::from_indexed_pixels(2, 2, vec![0, 0, 0, 0], None);
            let f2 = gif::Frame::from_indexed_pixels(2, 2, vec![1, 1, 1, 1], None);
            enc.write_frame(&f1).unwrap();
            enc.write_frame(&f2).unwrap();
            drop(enc);
            std::fs::write(&gif_path, buf).unwrap();
        }
        assert!(is_supported_image_path(&gif_path));
        let (loaded_gif, _) = load_image_file(&gif_path).expect("load gif");
        assert_eq!((loaded_gif.width, loaded_gif.height), (2, 2));
        assert_eq!(&loaded_gif.rgba[0..4], &[255, 0, 0, 255]);

        // 3. TIFF little-endian uncompressed RGBA
        let tiff_rgba = build_tiff(
            true,
            2,
            1,
            1,
            2,
            4,
            1,
            &[12, 34, 56, 200, 90, 80, 70, 255],
            None,
        );
        let tiff_path = dir.path().join("rgba.tiff");
        std::fs::write(&tiff_path, &tiff_rgba).unwrap();
        assert!(is_supported_image_path(&tiff_path));
        let (loaded_tiff, _) = load_image_file(&tiff_path).expect("load tiff rgba");
        assert_eq!(loaded_tiff.rgba, vec![12, 34, 56, 200, 90, 80, 70, 255]);

        // 4. TIFF big-endian PackBits grayscale (3 identical pixels = 0xFE 0x40 -> [64, 64, 64])
        let tiff_pb = build_tiff(false, 3, 1, 32773, 1, 1, 1, &[0xFE, 0x40], None);
        let (w, h, rgba) = decode_tiff(&tiff_pb).expect("tiff packbits");
        assert_eq!((w, h), (3, 1));
        assert_eq!(rgba, vec![64, 64, 64, 255, 64, 64, 64, 255, 64, 64, 64, 255]);

        // 5. TIFF Palette (ColorMap)
        let mut pal = vec![0u16; 768];
        pal[1] = 0xAA00; // R
        pal[256 + 1] = 0x5500; // G
        pal[512 + 1] = 0xFF00; // B
        let tiff_pal = build_tiff(true, 1, 1, 1, 3, 1, 1, &[1], Some(&pal));
        let (_, _, rgba_pal) = decode_tiff(&tiff_pal).expect("tiff palette");
        assert_eq!(rgba_pal, vec![0xAA, 0x55, 0xFF, 255]);

        // 6. TIFF Deflate (stored zlib block) + horizontal differencing Predictor=2
        // Raw RGB row: [10, 20, 30] and [25, 35, 50] -> delta-encoded: [10, 20, 30, 15, 15, 20]
        let raw_delta = [10u8, 20, 30, 15, 15, 20];
        let mut zlib = vec![0x78u8, 0x01, 0x01]; // zlib hdr + BFINAL=1, BTYPE=0 (stored)
        zlib.extend_from_slice(&(raw_delta.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(raw_delta.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(&raw_delta);
        zlib.extend_from_slice(&[0, 0, 0, 0]); // adler placeholder
        let tiff_deflate = build_tiff(true, 2, 1, 8, 2, 3, 2, &zlib, None);
        let (_, _, rgba_def) = decode_tiff(&tiff_deflate).expect("tiff deflate");
        assert_eq!(rgba_def, vec![10, 20, 30, 255, 25, 35, 50, 255]);

        // 7. Malformed TIFF rejected safely
        assert!(decode_tiff(b"not a tiff").is_err());
        assert!(decode_tiff(&tiff_rgba[..10]).is_err());
    }
}
