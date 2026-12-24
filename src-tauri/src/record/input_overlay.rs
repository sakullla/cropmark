//! R7 纯离线录屏键鼠可视化覆盖层（点击波纹高亮 + 按键提示胶囊）。
//!
//! 严格遵守离线隐私边界（R7 / R10）：
//! - 全部事件仅保存在短生命周期内存环形缓冲中（点击波纹 450ms、按键胶囊 1400ms）；
//! - 严禁将任何键盘输入写入日志或磁盘；
//! - 按键提示默认关闭，录制期间可一键关闭并立即清空内存缓冲（输入密码前随时关闭）。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::capture::buffer::Frame;

/// 点击波纹动效持续时间。
pub const CLICK_RIPPLE_TTL: Duration = Duration::from_millis(450);
/// 按键提示胶囊停留时间。
pub const KEYSTROKE_PILL_TTL: Duration = Duration::from_millis(1400);
const MAX_CLICKS: usize = 16;
const MAX_KEYSTROKES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickButton {
    Left,
    Right,
    Middle,
}

impl ClickButton {
    fn color(self) -> [u8; 3] {
        match self {
            Self::Left => [59, 130, 246],   // 钴蓝
            Self::Right => [239, 68, 68],   // 珊瑚红
            Self::Middle => [16, 185, 129], // 翡翠绿
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ClickEvent {
    pub x: i32,
    pub y: i32,
    pub button: ClickButton,
    pub at: Instant,
}

#[derive(Debug, Clone)]
pub struct KeystrokeEvent {
    pub label: String,
    pub at: Instant,
}

#[derive(Default)]
struct EventBuffer {
    clicks: VecDeque<ClickEvent>,
    keystrokes: VecDeque<KeystrokeEvent>,
}

/// 录屏会话与输入监听共享的内存态键鼠覆盖层状态。
pub struct InputOverlayState {
    clicks_enabled: AtomicBool,
    keys_enabled: AtomicBool,
    buffer: Mutex<EventBuffer>,
}

impl InputOverlayState {
    pub fn new(clicks_enabled: bool, keys_enabled: bool) -> Self {
        Self {
            clicks_enabled: AtomicBool::new(clicks_enabled),
            keys_enabled: AtomicBool::new(keys_enabled),
            buffer: Mutex::new(EventBuffer::default()),
        }
    }

    pub fn clicks_enabled(&self) -> bool {
        self.clicks_enabled.load(Ordering::Relaxed)
    }

    pub fn keys_enabled(&self) -> bool {
        self.keys_enabled.load(Ordering::Relaxed)
    }

    /// 切换点击高亮开关；关闭时立即清空内存中的待渲染波纹。
    pub fn set_clicks_enabled(&self, enabled: bool) {
        self.clicks_enabled.store(enabled, Ordering::SeqCst);
        if !enabled {
            self.buffer
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clicks
                .clear();
        }
    }

    /// 切换按键提示开关；关闭时立即清空内存中的按键胶囊（保护密码隐私）。
    pub fn set_keys_enabled(&self, enabled: bool) {
        self.keys_enabled.store(enabled, Ordering::SeqCst);
        if !enabled {
            self.buffer
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .keystrokes
                .clear();
        }
    }

    pub fn push_click(&self, x: i32, y: i32, button: ClickButton, now: Instant) {
        if !self.clicks_enabled() {
            return;
        }
        let mut buf = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
        prune_clicks(&mut buf.clicks, now);
        if buf.clicks.len() >= MAX_CLICKS {
            buf.clicks.pop_front();
        }
        buf.clicks.push_back(ClickEvent {
            x,
            y,
            button,
            at: now,
        });
    }

    pub fn push_keystroke(&self, label: String, now: Instant) {
        if !self.keys_enabled() || label.trim().is_empty() {
            return;
        }
        let mut buf = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
        prune_keystrokes(&mut buf.keystrokes, now);
        if buf
            .keystrokes
            .back()
            .is_some_and(|last| last.label == label && now.saturating_duration_since(last.at) < Duration::from_millis(220))
        {
            if let Some(last) = buf.keystrokes.back_mut() {
                last.at = now;
            }
            return;
        }
        if buf.keystrokes.len() >= MAX_KEYSTROKES {
            buf.keystrokes.pop_front();
        }
        buf.keystrokes.push_back(KeystrokeEvent { label, at: now });
    }

    /// 在帧编码前将当前活跃的点击波纹与按键提示胶囊合入成片像素缓冲。
    pub fn render_onto(
        &self,
        frame: &mut Frame,
        origin_x: i32,
        origin_y: i32,
        scale: f64,
        now: Instant,
    ) {
        let show_clicks = self.clicks_enabled();
        let show_keys = self.keys_enabled();
        if !show_clicks && !show_keys {
            return;
        }
        let (clicks, keystrokes) = {
            let mut buf = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
            prune_clicks(&mut buf.clicks, now);
            prune_keystrokes(&mut buf.keystrokes, now);
            let clicks: Vec<ClickEvent> = if show_clicks {
                buf.clicks.iter().copied().collect()
            } else {
                Vec::new()
            };
            let keys: Vec<KeystrokeEvent> = if show_keys {
                buf.keystrokes.iter().cloned().collect()
            } else {
                Vec::new()
            };
            (clicks, keys)
        };

        let scale = if scale.is_finite() && scale > 0.0 {
            scale as f32
        } else {
            1.0
        };
        for click in clicks {
            let cx = (click.x - origin_x) as f32;
            let cy = (click.y - origin_y) as f32;
            let margin = 36.0 * scale;
            if cx < -margin
                || cy < -margin
                || cx > frame.width as f32 + margin
                || cy > frame.height as f32 + margin
            {
                continue;
            }
            let age = now.saturating_duration_since(click.at);
            let t = (age.as_secs_f32() / CLICK_RIPPLE_TTL.as_secs_f32()).clamp(0.0, 1.0);
            paint_click_ripple(frame, cx, cy, click.button.color(), t, scale);
        }

        if !keystrokes.is_empty() {
            let text = keystrokes
                .iter()
                .map(|event| event.label.as_str())
                .collect::<Vec<_>>()
                .join("  ");
            let newest = keystrokes
                .last()
                .map(|event| now.saturating_duration_since(event.at))
                .unwrap_or_default();
            let fade = if newest > KEYSTROKE_PILL_TTL.saturating_sub(Duration::from_millis(250)) {
                let rem = KEYSTROKE_PILL_TTL
                    .saturating_sub(newest)
                    .as_secs_f32()
                    / 0.25;
                rem.clamp(0.0, 1.0)
            } else {
                1.0
            };
            paint_keystroke_pill(frame, &text, scale, fade);
        }
    }
}

fn prune_clicks(clicks: &mut VecDeque<ClickEvent>, now: Instant) {
    while clicks
        .front()
        .is_some_and(|event| now.saturating_duration_since(event.at) >= CLICK_RIPPLE_TTL)
    {
        clicks.pop_front();
    }
}

fn prune_keystrokes(keys: &mut VecDeque<KeystrokeEvent>, now: Instant) {
    while keys
        .front()
        .is_some_and(|event| now.saturating_duration_since(event.at) >= KEYSTROKE_PILL_TTL)
    {
        keys.pop_front();
    }
}

/// 组合键文本格式化（纯函数，便于跨平台测试）。
pub fn format_keystroke(
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
    key: &str,
) -> String {
    let key = key.trim();
    if key.is_empty() {
        return String::new();
    }
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if ctrl && !key.eq_ignore_ascii_case("Ctrl") {
        parts.push("Ctrl");
    }
    if alt && !key.eq_ignore_ascii_case("Alt") {
        parts.push("Alt");
    }
    if shift && !key.eq_ignore_ascii_case("Shift") {
        parts.push("Shift");
    }
    if meta && !key.eq_ignore_ascii_case("Win") && !key.eq_ignore_ascii_case("Cmd") {
        parts.push(if cfg!(target_os = "macos") { "Cmd" } else { "Win" });
    }
    parts.push(key);
    parts.join("+")
}

fn blend_pixel(rgba: &mut [u8], width: u32, height: u32, x: i32, y: i32, color: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 || alpha <= 0.002 {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let idx = (y as usize * width as usize + x as usize) * 4;
    if idx + 3 >= rgba.len() {
        return;
    }
    let inv = 1.0 - a;
    rgba[idx] = (f32::from(color[0]) * a + f32::from(rgba[idx]) * inv).round() as u8;
    rgba[idx + 1] = (f32::from(color[1]) * a + f32::from(rgba[idx + 1]) * inv).round() as u8;
    rgba[idx + 2] = (f32::from(color[2]) * a + f32::from(rgba[idx + 2]) * inv).round() as u8;
    rgba[idx + 3] = 255;
}

/// 在 `(cx, cy)` 绘制平滑抗锯齿扩散点击波纹。
fn paint_click_ripple(
    frame: &mut Frame,
    cx: f32,
    cy: f32,
    color: [u8; 3],
    t: f32,
    scale: f32,
) {
    let ease = 1.0 - (1.0 - t).powi(2);
    let fade = (1.0 - t).powf(1.35);
    let outer_r = (7.0 + 20.0 * ease) * scale;
    let ring_w = (2.4 * scale).max(1.5);
    let inner_r = (4.5 + 8.0 * ease) * scale;

    let min_x = ((cx - outer_r - ring_w - 2.0).floor() as i32).max(0);
    let max_x = ((cx + outer_r + ring_w + 2.0).ceil() as i32).min(frame.width as i32 - 1);
    let min_y = ((cy - outer_r - ring_w - 2.0).floor() as i32).max(0);
    let max_y = ((cy + outer_r + ring_w + 2.0).ceil() as i32).min(frame.height as i32 - 1);

    for y in min_y..=max_y {
        let dy = y as f32 + 0.5 - cy;
        for x in min_x..=max_x {
            let dx = x as f32 + 0.5 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            // 外扩散环
            let ring_dist = (dist - outer_r).abs();
            let ring_cov = (1.0 - (ring_dist - ring_w * 0.5).max(0.0)).clamp(0.0, 1.0);
            let ring_alpha = ring_cov * 0.88 * fade;
            // 中心柔光晕
            let fill_cov = (1.0 - (dist - inner_r).max(0.0)).clamp(0.0, 1.0);
            let fill_alpha = fill_cov * 0.24 * fade;
            let total = ring_alpha.max(fill_alpha);
            if total > 0.004 {
                blend_pixel(&mut frame.rgba, frame.width, frame.height, x, y, color, total);
            }
        }
    }
}

/// 在录制画面底部居中绘制深色半透明按键提示胶囊。
fn paint_keystroke_pill(frame: &mut Frame, text: &str, scale: f32, fade: f32) {
    if text.is_empty() || frame.width < 48 || frame.height < 28 || fade <= 0.01 {
        return;
    }
    let glyph_scale = (scale * 2.0).round().clamp(1.0, 4.0) as i32;
    let char_count = text.chars().count() as i32;
    let text_w = char_count * 6 * glyph_scale - glyph_scale;
    let text_h = 7 * glyph_scale;
    let pad_x = (10.0 * scale).round() as i32;
    let pad_y = (6.0 * scale).round() as i32;
    let pill_w = (text_w + pad_x * 2).min(frame.width as i32 - 8);
    let pill_h = (text_h + pad_y * 2).min(frame.height as i32 - 8);
    if pill_w <= 8 || pill_h <= 8 {
        return;
    }
    let margin_bottom = (14.0 * scale).round() as i32;
    let x0 = ((frame.width as i32 - pill_w) / 2).max(4);
    let y0 = (frame.height as i32 - pill_h - margin_bottom).max(4);
    let radius = (pill_h as f32 * 0.42).min(14.0 * scale);

    // 圆角半透明胶囊底板 + 细描边
    for py in y0..(y0 + pill_h) {
        for px in x0..(x0 + pill_w) {
            let d = rounded_rect_sdf(
                px as f32 + 0.5,
                py as f32 + 0.5,
                x0 as f32,
                y0 as f32,
                pill_w as f32,
                pill_h as f32,
                radius,
            );
            if d <= 1.0 {
                let cov = (0.5 - d).clamp(0.0, 1.0);
                let border = (1.0 - (d + 0.6).abs()).clamp(0.0, 1.0);
                if border > 0.2 {
                    blend_pixel(
                        &mut frame.rgba,
                        frame.width,
                        frame.height,
                        px,
                        py,
                        [248, 250, 252],
                        border * 0.24 * fade,
                    );
                }
                blend_pixel(
                    &mut frame.rgba,
                    frame.width,
                    frame.height,
                    px,
                    py,
                    [20, 23, 32],
                    cov * 0.84 * fade,
                );
            }
        }
    }

    // 胶囊文字居中绘制
    let text_x = x0 + (pill_w - text_w) / 2;
    let text_y = y0 + (pill_h - text_h) / 2;
    let mut cursor = text_x;
    for ch in text.chars() {
        if cursor + 5 * glyph_scale > x0 + pill_w - pad_x / 2 {
            break;
        }
        let rows = glyph_5x7(ch);
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..5 {
                if bits & (1 << (4 - col)) == 0 {
                    continue;
                }
                for dy in 0..glyph_scale {
                    for dx in 0..glyph_scale {
                        blend_pixel(
                            &mut frame.rgba,
                            frame.width,
                            frame.height,
                            cursor + col * glyph_scale + dx,
                            text_y + row as i32 * glyph_scale + dy,
                            [248, 250, 252],
                            0.96 * fade,
                        );
                    }
                }
            }
        }
        cursor += 6 * glyph_scale;
    }
}

fn rounded_rect_sdf(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let hx = (w * 0.5 - r).max(0.0);
    let hy = (h * 0.5 - r).max(0.0);
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - r
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100, 0b01000],
        '<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        '>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        '^' => [0b00100, 0b01010, 0b10001, 0b00000, 0b00000, 0b00000, 0b00000],
        _ => [0; 7],
    }
}

/// 当前平台/会话是否支持全局鼠标点击高亮捕获。
pub fn clicks_supported() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        !crate::platform::window_effects::wayland_session(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
        ) && crate::platform::window_effects::x11_skip_taskbar_available(
            std::env::var("DISPLAY").ok().as_deref(),
        )
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

/// 当前平台/会话是否支持全局按键提示胶囊捕获。
pub fn keystrokes_supported() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 平台级全局键鼠事件监听守卫：录制期间按需把点击坐标与按键标签推送到内存态
/// [`InputOverlayState`]，Drop 时彻底摘除钩子/退出线程。
/// 仅在对应开关开启时安装最小必要钩子（关闭按键提示时不安装任何键盘钩子）。
pub struct InputMonitor {
    clicks: bool,
    keys: bool,
    #[cfg(windows)]
    tid: u32,
    #[cfg(target_os = "linux")]
    stop: Arc<AtomicBool>,
    #[cfg(any(windows, target_os = "linux"))]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl InputMonitor {
    pub fn start(state: Arc<InputOverlayState>, clicks: bool, keys: bool) -> Option<Self> {
        let clicks = clicks && clicks_supported();
        let keys = keys && keystrokes_supported();
        if !clicks && !keys {
            return None;
        }
        #[cfg(windows)]
        {
            start_windows_monitor(state, clicks, keys)
        }
        #[cfg(target_os = "linux")]
        {
            let _ = keys;
            if !clicks {
                return None;
            }
            start_linux_monitor(state)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = (state, clicks, keys);
            None
        }
    }

    /// 根据当前开关状态按需启停或重建监听钩子：两项均关时立即卸载全局钩子。
    pub fn sync(monitor: &mut Option<Self>, state: &Arc<InputOverlayState>) {
        let want_clicks = state.clicks_enabled() && clicks_supported();
        let want_keys = state.keys_enabled() && keystrokes_supported();
        if !want_clicks && !want_keys {
            *monitor = None;
            return;
        }
        let matches = monitor
            .as_ref()
            .is_some_and(|active| active.clicks == want_clicks && active.keys == want_keys);
        if !matches {
            *monitor = None;
            *monitor = Self::start(Arc::clone(state), want_clicks, want_keys);
        }
    }
}

impl Drop for InputMonitor {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
            *WIN_OVERLAY_STATE
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = None;
            for _ in 0..10 {
                let posted =
                    unsafe { PostThreadMessageW(self.tid, WM_QUIT, WPARAM(0), LPARAM(0)) };
                if posted.is_ok()
                    || self
                        .thread
                        .as_ref()
                        .is_some_and(std::thread::JoinHandle::is_finished)
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
        #[cfg(target_os = "linux")]
        {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(windows)]
static WIN_OVERLAY_STATE: Mutex<Option<Arc<InputOverlayState>>> = Mutex::new(None);

#[cfg(windows)]
fn start_windows_monitor(
    state: Arc<InputOverlayState>,
    clicks: bool,
    keys: bool,
) -> Option<InputMonitor> {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, PeekMessageW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, MSG, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL,
    };

    *WIN_OVERLAY_STATE
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(state);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Option<u32>>(1);
    let thread = std::thread::Builder::new()
        .name("cropmark-record-input".into())
        .spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            // 强制为钩子线程提前创建 Win32 消息队列，消除 Drop 调 PostThreadMessageW 时的死锁竞态。
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let mouse_hook = if clicks {
                SetWindowsHookExW(WH_MOUSE_LL, Some(win_mouse_hook), None, 0).ok()
            } else {
                None
            };
            let key_hook = if keys {
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(win_key_hook), None, 0).ok()
            } else {
                None
            };
            if mouse_hook.is_none() && key_hook.is_none() {
                let _ = tx.send(None);
                return;
            }
            let _ = tx.send(Some(tid));
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Some(hook) = mouse_hook {
                let _ = UnhookWindowsHookEx(hook);
            }
            if let Some(hook) = key_hook {
                let _ = UnhookWindowsHookEx(hook);
            }
        })
        .ok()?;
    let Some(tid) = rx.recv_timeout(Duration::from_secs(2)).ok().flatten() else {
        *WIN_OVERLAY_STATE
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        let _ = thread.join();
        return None;
    };
    Some(InputMonitor {
        clicks,
        keys,
        tid,
        thread: Some(thread),
    })
}

#[cfg(windows)]
#[repr(C)]
struct WinMouseHookStruct {
    pt: windows::Win32::Foundation::POINT,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[cfg(windows)]
#[repr(C)]
struct WinKbdHookStruct {
    vk_code: u32,
    scan_code: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[cfg(windows)]
unsafe extern "system" fn win_mouse_hook(
    code: i32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN,
    };
    if code >= 0 {
        let button = match wparam.0 as u32 {
            WM_LBUTTONDOWN => Some(ClickButton::Left),
            WM_RBUTTONDOWN => Some(ClickButton::Right),
            WM_MBUTTONDOWN => Some(ClickButton::Middle),
            _ => None,
        };
        if let Some(button) = button {
            let info = lparam.0 as *const WinMouseHookStruct;
            if !info.is_null() {
                let pt = (*info).pt;
                if let Some(state) = WIN_OVERLAY_STATE
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                {
                    if state.clicks_enabled() {
                        state.push_click(pt.x, pt.y, button, Instant::now());
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

#[cfg(windows)]
unsafe extern "system" fn win_key_hook(
    code: i32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, WM_KEYDOWN, WM_SYSKEYDOWN};

    if code >= 0 && matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
        let info = lparam.0 as *const WinKbdHookStruct;
        if !info.is_null() {
            let vk = (*info).vk_code;
            if let Some(state) = WIN_OVERLAY_STATE
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
            {
                if state.keys_enabled() {
                    if let Some(key) = win_vk_label(vk) {
                        let down = |k: i32| (GetAsyncKeyState(k) as u16) & 0x8000 != 0;
                        let ctrl = down(VK_CONTROL.0 as i32);
                        let alt = down(VK_MENU.0 as i32);
                        let shift = down(VK_SHIFT.0 as i32);
                        let meta = down(VK_LWIN.0 as i32) || down(VK_RWIN.0 as i32);
                        let formatted = format_keystroke(ctrl, alt, shift, meta, key);
                        state.push_keystroke(formatted, Instant::now());
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

#[cfg(any(windows, test))]
fn win_vk_label(vk: u32) -> Option<&'static str> {
    match vk {
        0x08 => Some("Back"),
        0x09 => Some("Tab"),
        0x0D => Some("Enter"),
        0x1B => Some("Esc"),
        0x20 => Some("Space"),
        0x21 => Some("PgUp"),
        0x22 => Some("PgDn"),
        0x23 => Some("End"),
        0x24 => Some("Home"),
        0x25 => Some("Left"),
        0x26 => Some("Up"),
        0x27 => Some("Right"),
        0x28 => Some("Down"),
        0x2E => Some("Del"),
        0x30 => Some("0"),
        0x31 => Some("1"),
        0x32 => Some("2"),
        0x33 => Some("3"),
        0x34 => Some("4"),
        0x35 => Some("5"),
        0x36 => Some("6"),
        0x37 => Some("7"),
        0x38 => Some("8"),
        0x39 => Some("9"),
        0x41 => Some("A"),
        0x42 => Some("B"),
        0x43 => Some("C"),
        0x44 => Some("D"),
        0x45 => Some("E"),
        0x46 => Some("F"),
        0x47 => Some("G"),
        0x48 => Some("H"),
        0x49 => Some("I"),
        0x4A => Some("J"),
        0x4B => Some("K"),
        0x4C => Some("L"),
        0x4D => Some("M"),
        0x4E => Some("N"),
        0x4F => Some("O"),
        0x50 => Some("P"),
        0x51 => Some("Q"),
        0x52 => Some("R"),
        0x53 => Some("S"),
        0x54 => Some("T"),
        0x55 => Some("U"),
        0x56 => Some("V"),
        0x57 => Some("W"),
        0x58 => Some("X"),
        0x59 => Some("Y"),
        0x5A => Some("Z"),
        0x70 => Some("F1"),
        0x71 => Some("F2"),
        0x72 => Some("F3"),
        0x73 => Some("F4"),
        0x74 => Some("F5"),
        0x75 => Some("F6"),
        0x76 => Some("F7"),
        0x77 => Some("F8"),
        0x78 => Some("F9"),
        0x79 => Some("F10"),
        0x7A => Some("F11"),
        0x7B => Some("F12"),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn start_linux_monitor(state: Arc<InputOverlayState>) -> Option<InputMonitor> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::ConnectionExt as XprotoExt;

    if crate::platform::window_effects::wayland_session(
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").is_some(),
    ) {
        return None;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("cropmark-record-input".into())
        .spawn(move || {
            let Ok((conn, screen_num)) = x11rb::connect(None) else {
                return;
            };
            let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) else {
                return;
            };
            let mut prev_mask = 0u16;
            while !stop_flag.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(25));
                if !state.clicks_enabled() {
                    prev_mask = 0;
                    continue;
                }
                if let Ok(cookie) = conn.query_pointer(root) {
                    if let Ok(reply) = cookie.reply() {
                        let mask = u16::from(reply.mask);
                        let pressed = mask & !prev_mask;
                        let now = Instant::now();
                        if pressed & 0x0100 != 0 {
                            state.push_click(
                                i32::from(reply.root_x),
                                i32::from(reply.root_y),
                                ClickButton::Left,
                                now,
                            );
                        }
                        if pressed & 0x0200 != 0 {
                            state.push_click(
                                i32::from(reply.root_x),
                                i32::from(reply.root_y),
                                ClickButton::Middle,
                                now,
                            );
                        }
                        if pressed & 0x0400 != 0 {
                            state.push_click(
                                i32::from(reply.root_x),
                                i32::from(reply.root_y),
                                ClickButton::Right,
                                now,
                            );
                        }
                        prev_mask = mask;
                    }
                }
            }
        })
        .ok()?;
    Some(InputMonitor {
        clicks: true,
        keys: false,
        stop,
        thread: Some(thread),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_frame(width: u32, height: u32) -> Frame {
        Frame {
            width,
            height,
            rgba: [240u8, 240, 240, 255].repeat((width * height) as usize),
            scale: 1.0,
        }
    }

    #[test]
    fn click_ripple_paints_and_expires_after_ttl() {
        let state = InputOverlayState::new(true, false);
        let t0 = Instant::now();
        state.push_click(100, 80, ClickButton::Left, t0);

        let mut active = blank_frame(200, 160);
        let baseline = active.rgba.clone();
        state.render_onto(&mut active, 0, 0, 1.0, t0 + Duration::from_millis(80));
        assert_ne!(
            active.rgba, baseline,
            "active click ripple must paint visible ring pixels"
        );

        let mut expired = blank_frame(200, 160);
        state.render_onto(&mut expired, 0, 0, 1.0, t0 + CLICK_RIPPLE_TTL + Duration::from_millis(10));
        assert_eq!(
            expired.rgba, baseline,
            "expired click ripple must leave frame untouched"
        );
    }

    #[test]
    fn keystroke_pill_renders_when_enabled_and_clears_immediately_when_disabled() {
        let state = InputOverlayState::new(false, true);
        let t0 = Instant::now();
        state.push_keystroke(format_keystroke(true, false, true, false, "S"), t0);

        let mut frame = blank_frame(260, 120);
        let baseline = frame.rgba.clone();
        state.render_onto(&mut frame, 0, 0, 1.0, t0 + Duration::from_millis(50));
        assert_ne!(
            frame.rgba, baseline,
            "enabled keystroke HUD must paint dark pill on frame"
        );

        // 关闭开关后立即清空内存缓冲，随后再渲染不留任何残影
        state.set_keys_enabled(false);
        let mut cleared = blank_frame(260, 120);
        state.render_onto(&mut cleared, 0, 0, 1.0, t0 + Duration::from_millis(60));
        assert_eq!(cleared.rgba, baseline);

        // 重新打开后历史按键不会复活
        state.set_keys_enabled(true);
        let mut reopened = blank_frame(260, 120);
        state.render_onto(&mut reopened, 0, 0, 1.0, t0 + Duration::from_millis(70));
        assert_eq!(reopened.rgba, baseline);
    }

    #[test]
    fn format_keystroke_combines_modifiers_cleanly() {
        assert_eq!(format_keystroke(true, false, false, false, "C"), "Ctrl+C");
        assert_eq!(
            format_keystroke(true, true, true, false, "Del"),
            "Ctrl+Alt+Shift+Del"
        );
        assert_eq!(format_keystroke(false, false, false, false, "Enter"), "Enter");
        assert_eq!(format_keystroke(false, false, false, false, "  "), "");
    }

    #[test]
    fn input_overlay_never_logs_or_persists_keystrokes() {
        let source = include_str!("input_overlay.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(!code.contains("std::fs::"), "input overlay must never write to disk");
        assert!(!code.contains("log::"), "input overlay must never log keystrokes");
    }

    #[test]
    fn input_monitor_is_lazy_and_rapid_start_drop_never_deadlocks() {
        let state = Arc::new(InputOverlayState::new(false, false));
        assert!(
            InputMonitor::start(Arc::clone(&state), false, false).is_none(),
            "disabled overlay must not spawn any global hook"
        );
        let mut monitor = None;
        InputMonitor::sync(&mut monitor, &state);
        assert!(monitor.is_none());

        // 在支持点击/按键的平台上快速启停多轮，验证 Win32 PeekMessageW 消息队列预建无死锁。
        if clicks_supported() {
            for _ in 0..8 {
                state.set_clicks_enabled(true);
                state.set_keys_enabled(false);
                InputMonitor::sync(&mut monitor, &state);
                assert!(monitor.is_some());
                assert!(monitor.as_ref().is_some_and(|m| m.clicks && !m.keys));

                if keystrokes_supported() {
                    state.set_keys_enabled(true);
                    InputMonitor::sync(&mut monitor, &state);
                    assert!(monitor.as_ref().is_some_and(|m| m.clicks && m.keys));
                }

                state.set_clicks_enabled(false);
                state.set_keys_enabled(false);
                InputMonitor::sync(&mut monitor, &state);
                assert!(monitor.is_none(), "disabling both toggles must unload hooks immediately");
            }
        }
    }
}
