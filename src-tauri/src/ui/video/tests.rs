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

fn cleanup(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
}

#[test]
fn gif_clip_exposes_frame_timing_and_decodes_frames() {
    let path = encode_clip(RecordFormat::Gif);
    let mut clip = VideoClip::open(&path).expect("open gif");
    assert_eq!(clip.format(), VideoFormat::Gif);
    assert_eq!((clip.width(), clip.height()), (WIDTH, HEIGHT));
    assert_eq!(clip.frame_count(), 3);
    assert_eq!(clip.duration_ms(), 300);
    assert_eq!(clip.frame_start_ms(1), 100);
    assert_eq!(clip.index_at(120), 1);

    let first = clip.frame(0).expect("frame 0");
    let (red, green, _) = center(&first).into();
    assert!(red > green + 60, "first frame should stay red");
    let second = clip.frame(1).expect("frame 1");
    let (red, green, _) = center(&second).into();
    assert!(green > red + 40, "second frame should be green");
    cleanup(&path);
}

#[test]
fn webp_clip_decodes_lossy_animation_frames() {
    let path = encode_clip(RecordFormat::Webp);
    let mut clip = VideoClip::open(&path).expect("open webp");
    assert_eq!(clip.format(), VideoFormat::Webp);
    assert_eq!(clip.frame_count(), 3);
    assert!(clip.duration_ms() >= 200, "webp duration from header");
    let second = clip.frame(1).expect("frame 1");
    let [red, green, _] = center(&second);
    assert!(
        green > red + 30,
        "lossy webp frame should decode green-dominant, got ({red},{green})"
    );
    cleanup(&path);
}

#[test]
fn mp4_clip_decodes_h264_samples_with_duration() {
    let path = encode_clip(RecordFormat::Mp4);
    let mut clip = VideoClip::open(&path).expect("open mp4");
    assert_eq!(clip.format(), VideoFormat::Mp4);
    assert_eq!(clip.frame_count(), 3);
    assert_eq!(clip.duration_ms(), 300);
    let second = clip.frame(1).expect("frame 1");
    let [red, green, _] = center(&second);
    assert!(
        green > red + 40,
        "decoded mp4 frame should be green-dominant, got ({red},{green})"
    );
    cleanup(&path);
}

#[test]
fn playback_progress_and_seek_follow_the_timeline() {
    let path = encode_clip(RecordFormat::Gif);
    let mut playback = VideoPlayback::open(&path).expect("playback");
    assert!(playback.is_playing());
    assert_eq!(playback.duration_ms(), 300);
    let started = Instant::now();
    playback.advance(started + Duration::from_millis(120));
    assert_eq!(playback.position_ms(), 120);
    assert_eq!(playback.progress(), 0.4);
    playback.set_playing(false);
    playback.seek(0.9);
    assert_eq!(playback.position_ms(), 270);
    assert!(!playback.is_playing());
    cleanup(&path);
}

#[test]
fn unsupported_or_broken_files_return_readable_errors() {
    let path =
        std::env::temp_dir().join(format!("cropmark-video-broken-{}.gif", std::process::id()));
    std::fs::write(&path, b"not a gif").expect("write broken fixture");
    let error = VideoClip::open(&path).err().expect("broken gif must fail");
    assert!(error.message().contains(&i18n::t("record.preview.failed")));
    cleanup(&path);

    let unknown = std::env::temp_dir().join("cropmark-video-unknown.bin");
    let error = VideoClip::open(&unknown)
        .err()
        .expect("unknown extension must fail");
    assert!(matches!(error, VideoError::Unsupported(_)));
}

#[test]
fn time_format_uses_minutes_and_seconds() {
    assert_eq!(format_time(0), "00:00");
    assert_eq!(format_time(65_000), "01:05");
    assert_eq!(format_time(3_600_000), "60:00");
}
