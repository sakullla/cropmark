use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::capture::buffer::Frame;
use crate::record::encoder::open;
use crate::record::{RecordConfig, RecordFormat, RecordRegion};

use super::*;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;

fn solid(color: [u8; 4]) -> Frame {
    Frame {
        width: WIDTH,
        height: HEIGHT,
        rgba: color.repeat((WIDTH * HEIGHT) as usize),
        scale: 1.0,
    }
}

fn encode_clip(format: RecordFormat) -> PathBuf {
    let config = RecordConfig {
        format,
        fps: 10,
        quality: 80,
        max_duration_ms: 1_000,
        ..RecordConfig::default()
    };
    let region = RecordRegion::new(0, 0, WIDTH, HEIGHT);
    let mut encoder = open(&config, region).expect("test encoder");
    let path = encoder.temp_path().to_path_buf();
    for (index, color) in [[220u8, 30, 30, 255], [30, 200, 30, 255], [30, 30, 220, 255]]
        .into_iter()
        .enumerate()
    {
        encoder
            .push(&solid(color), index as u64 * 100)
            .expect("push frame");
    }
    encoder.finish(300).expect("finish clip");
    path
}

fn center(frame: &Frame) -> [u8; 3] {
    let center = ((frame.height / 2) * frame.width + frame.width / 2) as usize * 4;
    [
        frame.rgba[center],
        frame.rgba[center + 1],
        frame.rgba[center + 2],
    ]
}

#[test]
fn video_decode_seek_trim_async_drop_and_error_contract() {
    assert_eq!(format_time(0), "00:00");
    assert_eq!(format_time(65_000), "01:05");

    // 1. GIF / WebP / MP4 三格式解码校验
    for (format, expected_fmt) in [
        (RecordFormat::Gif, VideoFormat::Gif),
        (RecordFormat::Webp, VideoFormat::Webp),
        (RecordFormat::Mp4, VideoFormat::Mp4),
    ] {
        let path = encode_clip(format);
        let mut clip = VideoClip::open(&path).expect("open clip");
        assert_eq!(clip.format(), expected_fmt);
        assert_eq!((clip.width(), clip.height()), (WIDTH, HEIGHT));
        assert_eq!(clip.frame_count(), 3);
        let second = clip.frame(1).expect("frame 1");
        let [red, green, _] = center(&second);
        assert!(green > red + 30, "{format:?}: expected green frame 1, got ({red},{green})");
        drop(clip);
        let _ = std::fs::remove_file(&path);
    }

    // 2. 同步时间轴推进、seek 与裁剪区间钳制
    let gif = encode_clip(RecordFormat::Gif);
    let mut playback = VideoPlayback::open(&gif).expect("playback");
    let started = playback.last_update;
    playback.advance(started + Duration::from_millis(120));
    assert_eq!(playback.position_ms(), 120);
    playback.set_playing(false);
    playback.seek(0.9);
    assert_eq!(playback.position_ms(), 270);
    playback.set_trim_range_ms(100, 220);
    let (trim_start, trim_end) = playback.trim_range_ms();
    assert!(trim_start <= trim_end);
    drop(playback);

    // 3. 异步后台解码与 Drop 释放文件句柄
    {
        let mut async_pb = VideoPlayback::open_async(&gif).expect("async playback");
        assert!(async_pb.frame().is_some());
        async_pb.set_playing(false);
        async_pb.seek(0.45);
        let deadline = Instant::now() + Duration::from_secs(2);
        while async_pb.is_decoding() && Instant::now() < deadline {
            async_pb.poll_decoded();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!async_pb.is_decoding());
        let [red, green, _] = center(async_pb.frame().expect("decoded frame"));
        assert!(green > red + 30);
    }
    std::fs::remove_file(&gif).expect("temp file must be removable immediately after drop");

    // 4. 损坏与不支持格式返回可读错误
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken.gif");
    std::fs::write(&broken, b"not a gif").unwrap();
    assert!(VideoClip::open(&broken).is_err());
    assert!(matches!(
        VideoClip::open(&dir.path().join("unknown.bin")),
        Err(VideoError::Unsupported(_))
    ));
}
