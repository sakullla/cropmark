use std::path::PathBuf;
use std::time::Duration;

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
    let started = playback.last_update;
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

#[test]
fn async_playback_decodes_frames_on_background_thread_and_releases_file_on_drop() {
    let path = encode_clip(RecordFormat::Gif);
    let caller_thread = std::thread::current().id();
    {
        let mut playback = VideoPlayback::open_async(&path).expect("async playback");
        assert!(playback.frame().is_some(), "first frame is ready immediately");
        playback.set_playing(false);
        playback.seek(0.45);
        assert!(playback.is_decoding(), "seek should enqueue off-thread decode");

        let deadline = Instant::now() + Duration::from_secs(2);
        while playback.is_decoding() && Instant::now() < deadline {
            playback.poll_decoded();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !playback.is_decoding(),
            "background decode worker should deliver target frame promptly"
        );
        assert_ne!(
            playback.last_decode_thread,
            Some(caller_thread),
            "frame decoding must run on a dedicated background thread"
        );
        let [red, green, _] = center(playback.frame().expect("decoded frame"));
        assert!(
            green > red + 40,
            "async seeked frame 1 should be green-dominant, got ({red},{green})"
        );
    }
    // 后台线程在 Drop 时同步收尾释放文件句柄，删除临时文件必须成功。
    std::fs::remove_file(&path).expect("temp file must be removable right after drop");
}

#[test]
fn video_view_card_renders_controls_and_stops_repaint_when_paused() {
    use egui_kittest::{kittest::Queryable, Harness};

    let path = encode_clip(RecordFormat::Gif);
    let view = VideoView::open(&path, "GIF").expect("open video view");
    let now = Instant::now();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(380.0, 220.0))
        .with_context_setup(|ctx| {
            ctx.set_fonts(crate::ui::fonts::font_definitions().0);
        })
        .build_ui_state(
            |ui, state: &mut (VideoView, bool)| {
                state.1 = state.0.ui(ui, now);
            },
            (view, true),
        );
    harness.run();
    assert!(harness.state().1, "playing video should request repaints");
    assert!(harness.query_by_label("GIF").is_some());

    harness.get_by_label(&i18n::t("record.bar.pause")).click();
    harness.run();
    assert!(
        !harness.state().0.playback().is_playing(),
        "clicking pause should pause playback"
    );
    assert!(
        !harness.state().1,
        "paused idle video should not request continuous repaints"
    );

    drop(harness);
    cleanup(&path);
}

#[test]
fn async_seek_and_return_ignores_stale_decode_and_stops_decoding_state() {
    let path = encode_clip(RecordFormat::Gif);
    {
        let mut playback = VideoPlayback::open_async(&path).expect("async playback");
        playback.set_playing(false);
        let [red0, green0, blue0] = center(playback.frame().expect("frame 0"));
        assert!(red0 > green0 + 60 && red0 > blue0 + 60, "frame 0 is red");

        // 跳到第 2 帧（蓝色），让后台解码完成并把旧帧投递进通道，但不消费。
        playback.seek(0.95);
        assert!(playback.is_decoding());
        std::thread::sleep(Duration::from_millis(60));

        // 立即跳回已缓存的第 0 帧（红色）：必须撤销旧请求、退出解码态，且不被通道里的第 2 帧覆盖。
        playback.seek(0.0);
        assert!(
            !playback.is_decoding(),
            "returning to cached frame 0 must immediately stop decoding state"
        );
        assert!(
            !playback.poll_decoded(),
            "stale frame 2 decoded for superseded request must be ignored"
        );
        assert!(
            !playback.is_decoding(),
            "ignoring stale decode must not re-enter decoding loop"
        );
        let [red, green, blue] = center(playback.frame().expect("frame remains 0"));
        assert!(
            red > green + 60 && red > blue + 60,
            "current frame must stay red frame 0, got ({red},{green},{blue})"
        );

        // 后续再跳到第 1 帧（绿色）仍能正常解码送达。
        playback.seek(0.45);
        assert!(playback.is_decoding());
        let deadline = Instant::now() + Duration::from_secs(2);
        while playback.is_decoding() && Instant::now() < deadline {
            playback.poll_decoded();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!playback.is_decoding());
        let [red1, green1, _] = center(playback.frame().expect("frame 1"));
        assert!(
            green1 > red1 + 40,
            "subsequent seek to frame 1 should still decode green, got ({red1},{green1})"
        );
    }
    cleanup(&path);
}
