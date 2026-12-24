//! macOS 区域选区壳:objc2 无边框 NSPanel + CG 位图呈现 + AppKit 事件转发。
//!
//! 交互语义全部由平台无关选区引擎(`capture::selection`)决定;本壳只把
//! 鼠标(左/右/移动/拖拽)与键盘(方向键/Shift/Enter/Esc/C)事件以物理像素
//! 坐标喂给引擎,并把引擎的合成位图 present 到屏幕(ADR-001/006)。右键=菜单、
//! Esc=取消;Enter 确认;操作条/菜单动作经 `RegionOutcome` 交回会话层分发,
//! 与 `shell/windows.rs` 同构(ShellHooks 零 WebView 依赖模式)。
//!
//! 窗口模式对标 Apple screencapture:每屏一个 borderless NSPanel
//! (NonactivatingPanel + screen saver window level + CanJoinAllSpaces).
//! Cropmark 是 Accessory 托盘应用;macOS 14+ 的 `NSApp.activate()` 不会抢焦点.
//! 选区开始时把激活策略切到 Regular,面板才能盖住其它应用并收下鼠标;
//! 结束后由 `front::demote_if_idle` 退回 Accessory.自定义 NSPanel 子类放行
//! canBecomeKeyWindow,并绕过 constrainFrameRect(否则 AppKit 会把全屏框压到菜单栏下方).
//! 内容视图为自定义 NSView,`drawRect:` 中经 CGImage 绘制合成帧(引擎输出 RGBA→BGRA,
//! kCGBitmapByteOrder32Little|kCGImageAlphaPremultipliedFirst).
//! 鼠标坐标用 `NSEvent.mouseLocation`(AppKit 左下原点)换到引擎左上原点;事件泵
//! 像 Windows 壳的窗口过程一样直接转发,不把输入只交给 NSView 响应链.
//! 首帧 `present` 前用同一套 frame/view backing 映射 seed 指针。指针在窗框外
//! 或读数无效时不 seed,避免把 (0,0) 画成放大镜;映射走 backing→engine,不硬乘
//! monitor.scale。录屏/长截图走同一个 `start_shell`。
//! 元素级吸附不在主线程查询:主线程先解析 `NSScreen` 几何并处理 AX 授权提示,
//! 再把光标请求交给 `SnapWorker`。首帧前的有效种子只写放大镜坐标;worker 创建后
//! 才把它变成 `PointerMove` 请求并提交,不在主线程 hit,也不等结果。worker 只使用
//! 预计算几何、`CGWindowList` 与 AX 链,不调用 AppKit。结果由主 run loop 定时器
//! 轮询,命中变化时重绘;无响应目标时 UI 不等待,Esc 与自由框选仍走引擎。
//! 光标提示按引擎 `cursor_for` 映射:选区内部→开手(拖移中闭合手)、手柄/边→
//! resize(SF Symbol 自绘)、chrome→箭头、空白→双色十字(浅芯深描边、热点镂空);
//! 符号不可用时退回该双色十字,不使用系统 `crosshairCursor`(ADR-1/ADR-5).
//! 光标切换不阻断选择/确认/取消.
//! 文本输入(R21):文本工具激活时 `keyDown:` 经 `interpretKeyEvents:` 交给系统
//! 输入上下文,视图实现 `NSTextInputClient`(insertText/setMarkedText/候选窗定位),
//! IME 组合串作为 preedit 交给引擎绘制、提交串走 Text 事件;输入法不可用时
//! ASCII 直输仍经 insertText 到达引擎,选择/确认/取消完全不受影响.
//!
//! 注意:本模块只能在 macOS 编译;Windows/Linux 主机上的离线核对以
//! windows.rs 逐块对照 + `geometry::appkit_global_to_physical` 测试为准.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{define_class, msg_send, sel, AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy,
    NSBackingStoreType, NSCursor, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSGraphicsContext, NSImage, NSResponder, NSRunningApplication, NSScreen, NSTextInputClient,
    NSTextInputContext, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_core_foundation::{
    kCFRunLoopCommonModes, CFAbsoluteTimeGetCurrent, CFRetained, CFRunLoop, CFRunLoopTimer, CFType,
    CGFloat, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    kCGFloatingWindowLevel, kCGScreenSaverWindowLevel, CGBitmapInfo, CGColorRenderingIntent,
    CGColorSpace, CGContext, CGDataProvider, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
    CGInterpolationQuality,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSNotFound, NSPoint, NSRange, NSRangePointer, NSRect, NSSize,
    NSString,
};

use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;
use crate::capture::geometry::{self, MonitorGeom};
#[cfg(test)]
use crate::capture::geometry::PhysicalRect;
use crate::capture::scroll::CaptureAxis;
use crate::capture::selection::composer::{self, Composer};
use crate::capture::selection::{
    AnnotationOptions, AnnotationTool, CursorHint, EngineOutcome, EngineState, FeatureFlags,
    InputEvent, LogicalKey, Scene, SelectionAction, SelectionEngine, SnapWorker, ToolMode,
};
use crate::capture::session::QuietAction;
use super::{
    window_capture_request, RegionOutcome, ShellHooks, WindowCaptureRequest, WorkspaceOutcome,
    WorkspaceRequest,
};
use crate::capture::snap::{FrameSnap, SnapContext};

// macOS Carbon 键码(HIToolbox/Events.h,kVK_*;与键盘布局无关的物理键位)。
const KC_ANSI_C: u16 = 0x08;
const KC_ANSI_D: u16 = 0x02;
const KC_ANSI_F: u16 = 0x03;
const KC_ANSI_U: u16 = 0x20;
const KC_ANSI_V: u16 = 0x09;
const KC_ANSI_Z: u16 = 0x06;
const KC_ANSI_Y: u16 = 0x10;
const KC_ANSI_COMMA: u16 = 0x2B;
const KC_ANSI_PERIOD: u16 = 0x2F;
const KC_DELETE: u16 = 0x33;
const KC_TAB: u16 = 0x30;
const KC_SPACE: u16 = 0x31;
const KC_RETURN: u16 = 0x24;
const KC_ESCAPE: u16 = 0x35;
const KC_HOME: u16 = 0x73;
const KC_END: u16 = 0x77;
const KC_LEFT: u16 = 0x7B;
const KC_RIGHT: u16 = 0x7C;
const KC_DOWN: u16 = 0x7D;
const KC_UP: u16 = 0x7E;
const KC_FORWARD_DELETE: u16 = 0x75;
// 标注工具快捷键(与预览编辑器一致:A/R/E/L/M/B/H/P/N/T)。
const KC_ANSI_A: u16 = 0x00;
const KC_ANSI_B: u16 = 0x0B;
const KC_ANSI_E: u16 = 0x0E;
const KC_ANSI_G: u16 = 0x05;
const KC_ANSI_H: u16 = 0x04;
const KC_ANSI_K: u16 = 0x28;
const KC_ANSI_L: u16 = 0x25;
const KC_ANSI_M: u16 = 0x2E;
const KC_ANSI_N: u16 = 0x2D;
const KC_ANSI_P: u16 = 0x23;
const KC_ANSI_R: u16 = 0x0F;
const KC_ANSI_S: u16 = 0x01;
const KC_ANSI_T: u16 = 0x11;
const KC_ANSI_X: u16 = 0x07;

/// 引擎 + 合成/呈现缓冲。独立成结构使呈现路径可脱离旧壳窗口句柄测量。
struct Canvas {
    engine: SelectionEngine,
    composer: Composer,
    /// 引擎输出的 RGBA 合成帧(长度与冻结帧一致);CGImage 直接读这块,不再 swizzle。
    scratch: Vec<u8>,
    /// 兼容 Windows 壳字段;macOS 走 RGBA 直出,保持空缓冲。
    #[allow(dead_code)]
    present_buf: Vec<u8>,
    width: i32,
    height: i32,
    /// 上一帧场景;脏矩形增量合成用。首帧为 None。
    last_scene: Option<Scene>,
}

struct ShellState {
    hooks: ShellHooks,
    canvas: Canvas,
    /// 逻辑点→物理像素换算系数(取自捕获时的屏幕 backingScale)。
    scale: f64,
    /// 冻结帧 DPI 缩放(frame.scale):十字光标按它 keyed 重建。
    frame_scale: f64,
    /// 选区窗 AppKit 框(左下原点),供 `NSEvent.mouseLocation` 换算兜底.
    frame_x: f64,
    frame_y: f64,
    frame_h: f64,
    /// 最近一次 Redraw 合成的 CGImage;provider 不持有数据,
    /// 由 `canvas.scratch`(定容,地址不漂移)保活。
    image: Option<CFRetained<CGImage>>,
    /// 有待 AppKit 合批刷新的合成帧;只 setNeedsDisplay,不强制 display。
    dirty: bool,
    outcome: Option<RegionOutcome>,
    /// Window 工作区确认的窗口抓取请求;与 `outcome` 互斥,二者先到者结束会话。
    window_outcome: Option<WindowCaptureRequest>,
    timing: bool,
    /// 选区层 present 日志节流,避免每次鼠标移动刷 stderr。
    last_present_log: Option<Instant>,
    /// 最近一次应用的壳内光标形态;未变化时跳过 set。
    applied_cursor: Option<CursorKind>,
    /// resize 自绘光标缓存(懒构建;符号不可用时保持 None,显示时退回十字)。
    resize_cursors: ResizeCursors,
    /// 当前壳会话唯一递增代际（用于拦截旧壳懒加载线程的迟到回调）。
    session_id: u64,
    /// 本次壳启动时的关闭代际基线;泵检测到代际变化即取消(ADR-16/17)。
    close_baseline: u64,
    /// 派发方主线程进入超时后置位:迟到的壳在泵内自行退出,不悬挂在屏幕上。
    abandoned: Arc<AtomicBool>,
    /// IME 组合(未提交)文本与选区;None = 无组合。
    marked: Option<MarkedText>,
    /// 当前是否处于文本输入态（文字标注或窗口速搜抽屉）：决定窗口层级与 IMK 放行。
    text_input_active: bool,
    /// 最近一次送入 `interpretKeyEvents:` 的按键是否携带 Shift（用于区分 Enter 提交与 Shift+Enter 换行）。
    last_key_shift: bool,
    /// 按 Space 懒加载全显示器窗口候选是否正在后台执行，防重复派发。
    windows_load_in_flight: bool,
    window: Option<Retained<KeyWindow>>,
    view: Option<Retained<SelectionView>>,
    monitor: Option<Retained<AnyObject>>,
    done: Option<Sender<Result<WorkspaceOutcome, CaptureError>>>,
    /// 会话吸附线程。平台 hit 卡住时 Drop 只分离,不在主线程 join。
    snap: Option<SnapWorker>,
    /// 主 run loop 上的结果轮询定时器;壳结束时 invalidate。
    snap_timer: Option<CFRetained<CFRunLoopTimer>>,
}

/// IME 组合串与选中区间;长度单位与 `NSRange` 一致(UTF-16 码元)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MarkedText {
    text: String,
    selected: NSRange,
}

impl MarkedText {
    fn utf16_len(&self) -> usize {
        self.text.encode_utf16().count()
    }
}

/// 壳内光标形态:引擎提示在上层细化(移动提示拖移中变为闭合手)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorKind {
    Crosshair,
    OpenHand,
    ClosedHand,
    Arrow,
    ResizeNS,
    ResizeEW,
    ResizeNWSE,
    ResizeNESW,
}

/// 引擎提示 + 引擎状态 → 壳内光标形态;仅 Move 需要状态(拖移中闭合手)。
fn cursor_kind(hint: CursorHint, state: &EngineState) -> CursorKind {
    match hint {
        CursorHint::Crosshair => CursorKind::Crosshair,
        CursorHint::Move => {
            if matches!(state, EngineState::Moving { .. }) {
                CursorKind::ClosedHand
            } else {
                CursorKind::OpenHand
            }
        }
        CursorHint::Pointer | CursorHint::Arrow => CursorKind::Arrow,
        CursorHint::ResizeNS => CursorKind::ResizeNS,
        CursorHint::ResizeEW => CursorKind::ResizeEW,
        CursorHint::ResizeNWSE => CursorKind::ResizeNWSE,
        CursorHint::ResizeNESW => CursorKind::ResizeNESW,
    }
}

/// resize 提示 → SF Symbol 名(ADR-5;macOS 11+,部署下限 14);非 resize
/// 形态返回 None(使用系统光标)。符号不可用时由调用方退回十字。
fn resize_symbol(kind: CursorKind) -> Option<&'static str> {
    match kind {
        CursorKind::ResizeNS => Some("arrow.up.and.down"),
        CursorKind::ResizeEW => Some("arrow.left.and.right"),
        CursorKind::ResizeNWSE => Some("arrow.up.left.and.arrow.down.right"),
        CursorKind::ResizeNESW => Some("arrow.up.right.and.arrow.down.left"),
        _ => None,
    }
}

/// SF Symbol 自绘 resize 光标:固定 18pt,热点取图像中心;符号不可用返回 None。
fn build_resize_cursor(kind: CursorKind) -> Option<Retained<NSCursor>> {
    let name = NSString::from_str(resize_symbol(kind)?);
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&name, None)?;
    let size = NSSize {
        width: 18.0,
        height: 18.0,
    };
    image.setSize(size);
    let hot_spot = NSPoint {
        x: size.width / 2.0,
        y: size.height / 2.0,
    };
    Some(NSCursor::initWithImage_hotSpot(
        NSCursor::alloc(),
        &image,
        hot_spot,
    ))
}

/// 双色十字像素:浅色线芯 + 深色描边;Empty 为透明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrosshairPixel {
    Empty,
    Core,
    Outline,
}

/// 运行时十字规格(奇数边长,热点在交叉点)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CrosshairSprite {
    size: usize,
    arm: usize,
    /// 线芯宽度(物理像素,奇数)。100% 为 3;更高缩放送入后抬到奇数,使热点仍在中心像素。
    thickness: usize,
}

impl CrosshairSprite {
    /// 1x 基准臂长(物理像素);实际臂长按 frame.scale 缩放。
    const BASE_ARM: usize = 10;

    /// 100% 线芯宽度。随 scale 成倍加粗,偶数结果再加 1,保证奇数宽。
    fn thickness_for_scale(scale: f64) -> usize {
        let raw = ((3.0 * scale.max(0.1)).round() as usize).max(3);
        if raw % 2 == 0 {
            raw + 1
        } else {
            raw
        }
    }

    /// 最小双色位图(光标创建失败时的兜底规格)。线芯仍为 3 物理像素。
    const fn fallback() -> Self {
        Self {
            size: 9,
            arm: 3,
            thickness: 3,
        }
    }

    /// 按冻结帧 DPI 缩放生成规格:臂长与线芯都随 frame.scale 缩放
    /// (200% 时臂长翻倍,线芯从 3 加到 7)。边长保持奇数,热点在交叉点。
    fn for_scale(scale: f64) -> Self {
        let arm = ((Self::BASE_ARM as f64) * scale.max(0.1)).round().max(3.0) as usize;
        let thickness = Self::thickness_for_scale(scale);
        let radius = arm.max(thickness / 2) + 2;
        Self {
            size: radius * 2 + 1,
            arm,
            thickness,
        }
    }

    fn hotspot(self) -> (usize, usize) {
        let center = self.size / 2;
        (center, center)
    }

    /// 线芯:横竖臂宽为 `thickness`,沿臂距中心 1..=arm。中心热点像素由
    /// `pixel` 镂空,指针像素经镂空处直接可见。
    fn is_core(self, x: usize, y: usize) -> bool {
        let center = self.size / 2;
        if x == center && y == center {
            return false;
        }
        let dx = x.abs_diff(center);
        let dy = y.abs_diff(center);
        let half = self.thickness / 2;
        let horizontal = dy <= half && (1..=self.arm).contains(&dx);
        let vertical = dx <= half && (1..=self.arm).contains(&dy);
        horizontal || vertical
    }

    fn pixel(self, x: usize, y: usize) -> CrosshairPixel {
        if x >= self.size || y >= self.size {
            return CrosshairPixel::Empty;
        }
        let center = self.size / 2;
        // 中心热点像素镂空:热点仍对准指针像素,但该像素透明。
        if x == center && y == center {
            return CrosshairPixel::Empty;
        }
        if self.is_core(x, y) {
            return CrosshairPixel::Core;
        }
        let x0 = x.saturating_sub(1);
        let y0 = y.saturating_sub(1);
        let x1 = (x + 1).min(self.size - 1);
        let y1 = (y + 1).min(self.size - 1);
        for nx in x0..=x1 {
            for ny in y0..=y1 {
                if (nx != x || ny != y) && self.is_core(nx, ny) {
                    return CrosshairPixel::Outline;
                }
            }
        }
        CrosshairPixel::Empty
    }

    fn rgba(self) -> Vec<u8> {
        let mut out = vec![0u8; self.size * self.size * 4];
        for y in 0..self.size {
            for x in 0..self.size {
                let i = (y * self.size + x) * 4;
                match self.pixel(x, y) {
                    CrosshairPixel::Core => {
                        out[i] = 0xf7;
                        out[i + 1] = 0xf7;
                        out[i + 2] = 0xf7;
                        out[i + 3] = 0xff;
                    }
                    CrosshairPixel::Outline => {
                        out[i] = 0x14;
                        out[i + 1] = 0x14;
                        out[i + 2] = 0x14;
                        out[i + 3] = 0xff;
                    }
                    CrosshairPixel::Empty => {}
                }
            }
        }
        out
    }
}

unsafe extern "C-unwind" fn release_rgba_vec(
    info: *mut c_void,
    _data: NonNull<c_void>,
    _size: usize,
) {
    if !info.is_null() {
        drop(Box::from_raw(info.cast::<Vec<u8>>()));
    }
}

fn nsimage_from_rgba(pixels: Vec<u8>, size: usize, point_size: f64) -> Option<Retained<NSImage>> {
    let boxed = Box::new(pixels);
    let data_ptr = boxed.as_ptr();
    let data_len = boxed.len();
    let info = Box::into_raw(boxed).cast::<c_void>();
    let Some(provider) = (unsafe {
        CGDataProvider::with_data(
            info,
            data_ptr.cast::<c_void>(),
            data_len,
            Some(release_rgba_vec),
        )
    }) else {
        unsafe { drop(Box::from_raw(info.cast::<Vec<u8>>())) };
        return None;
    };
    let space = CGColorSpace::new_device_rgb()?;
    let bitmap_info = CGBitmapInfo(CGImageAlphaInfo::Last.0 | CGImageByteOrderInfo::Order32Big.0);
    let cg_image = unsafe {
        CGImage::new(
            size,
            size,
            8,
            32,
            size * 4,
            Some(&space),
            bitmap_info,
            Some(&provider),
            std::ptr::null::<CGFloat>(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }?;
    let ns_size = NSSize {
        width: point_size,
        height: point_size,
    };
    let image: Retained<NSImage> =
        unsafe { msg_send![NSImage::alloc(), initWithCGImage: &*cg_image, size: ns_size] };
    Some(image)
}

/// 由十字规格生成 NSCursor。位图按物理像素生成,NSImage 尺寸按
/// frame.scale 折算为点,使线芯宽度与规格一致。
fn cursor_from_sprite(sprite: CrosshairSprite, scale: f64) -> Option<Retained<NSCursor>> {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let image = nsimage_from_rgba(sprite.rgba(), sprite.size, sprite.size as f64 / scale)?;
    let (hot_x, hot_y) = sprite.hotspot();
    Some(NSCursor::initWithImage_hotSpot(
        NSCursor::alloc(),
        &image,
        NSPoint {
            x: hot_x as f64 / scale,
            y: hot_y as f64 / scale,
        },
    ))
}

/// Crosshair 提示使用的双色十字;按 frame.scale keyed 缓存,缩放变化时
/// 重建而非进程级单例。主规格失败则用最小双色位图,不退回
/// `NSCursor::crosshairCursor`(ADR-1)。
fn dual_crosshair_cursor(scale: f64) -> Retained<NSCursor> {
    thread_local! {
        static CACHED: RefCell<HashMap<u64, Retained<NSCursor>>> =
            RefCell::new(HashMap::new());
    }
    CACHED.with(|slot| {
        let mut cache = slot.borrow_mut();
        cache
            .entry(scale.to_bits())
            .or_insert_with(|| {
                cursor_from_sprite(CrosshairSprite::for_scale(scale), scale)
                    .or_else(|| cursor_from_sprite(CrosshairSprite::fallback(), scale))
                    .expect("最小双色十字位图应能生成 NSCursor")
            })
            .clone()
    })
}

/// resize 自绘光标缓存;首次使用时构建,构建失败保持 None。
#[derive(Default)]
struct ResizeCursors {
    ns: Option<Retained<NSCursor>>,
    ew: Option<Retained<NSCursor>>,
    nwse: Option<Retained<NSCursor>>,
    nesw: Option<Retained<NSCursor>>,
}

impl ResizeCursors {
    fn get(&mut self, kind: CursorKind) -> Option<Retained<NSCursor>> {
        let slot = match kind {
            CursorKind::ResizeNS => &mut self.ns,
            CursorKind::ResizeEW => &mut self.ew,
            CursorKind::ResizeNWSE => &mut self.nwse,
            CursorKind::ResizeNESW => &mut self.nesw,
            _ => return None,
        };
        if slot.is_none() {
            *slot = build_resize_cursor(kind);
        }
        slot.clone()
    }
}

thread_local! {
    static STATE: RefCell<Option<ShellState>> = const { RefCell::new(None) };
}

// 自定义内容视图:接收鼠标/键盘并转发引擎;drawRect 绘制缓存位图。
define_class!(
    // SAFETY: superclass 是 NSView;仅覆盖事件转发与绘制,无额外契约。
    #[unsafe(super(NSView))]
    #[name = "CropmarkSelectionView"]
    #[thread_kind = MainThreadOnly]
    struct SelectionView;

    impl SelectionView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            forward_mouse(self, event, MouseInput::LeftDown);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            forward_mouse(self, event, MouseInput::LeftUp);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            forward_mouse(self, event, MouseInput::Move);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            forward_mouse(self, event, MouseInput::Move);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            forward_mouse(self, event, MouseInput::RightDown);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            forward_mouse(self, event, MouseInput::Scroll);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            handle_view_key_down(self, event);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            draw_cached_image(self);
        }

        /// AppKit 重建光标矩形时登记整块选区,使询问到的是当前形态。
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let Some(cursor) = cursor_image_for_active_state() else {
                return;
            };
            self.addCursorRect_cursor(self.bounds(), &cursor);
        }

        /// 指针进出光标矩形时 AppKit 会询问;此时按当前形态设置,不依赖上一次形态是否变化。
        #[unsafe(method(cursorUpdate:))]
        fn cursor_update(&self, _event: &NSEvent) {
            STATE.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    push_cursor(state);
                }
            });
        }
    }

    // NSTextInputClient(R21):文本工具激活时 `interpretKeyEvents:` 把键盘交给系统
    // 输入上下文,组合/提交回调到这里;组合串作为 preedit、提交串作为 Text 事件
    // 转发给选区引擎,壳不自行保存编辑状态(IME 不可用时 ASCII 直输同路径)。
    unsafe impl NSTextInputClient for SelectionView {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, _replacement_range: NSRange) {
            apply_committed_text(self, input_text(string));
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(
            &self,
            string: &AnyObject,
            selected_range: NSRange,
            _replacement_range: NSRange,
        ) {
            apply_marked_text(self, marked_from_input(input_text(string), selected_range));
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            let had_marked = with_shell_state(|state| state.marked.take().is_some()).unwrap_or(false);
            if had_marked {
                dispatch_input(self, InputEvent::Composition(String::new()));
                if let Some(ctx) = self.inputContext() {
                    ctx.discardMarkedText();
                    ctx.invalidateCharacterCoordinates();
                }
            }
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            state_marked().is_some()
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            compute_marked_range(committed_utf16_len(), state_marked().as_ref())
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            compute_selected_range(committed_utf16_len(), state_marked().as_ref())
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes_for_marked_text(&self) -> Retained<NSArray<NSString>> {
            NSArray::new()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        unsafe fn attributed_substring(
            &self,
            range: NSRange,
            actual_range: NSRangePointer,
        ) -> Option<Retained<NSAttributedString>> {
            let committed = committed_text_string();
            if let Some((slice, resolved)) = utf16_substring_range(&committed, range) {
                if !actual_range.is_null() {
                    unsafe { *actual_range = resolved };
                }
                let ns = NSString::from_str(&slice);
                Some(NSAttributedString::from_nsstring(&ns))
            } else {
                if !actual_range.is_null() {
                    unsafe { *actual_range = not_found_range() };
                }
                None
            }
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        unsafe fn first_rect(&self, range: NSRange, actual_range: NSRangePointer) -> NSRect {
            if !actual_range.is_null() {
                unsafe { *actual_range = range };
            }
            caret_screen_rect().unwrap_or_default()
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index_for_point(&self, _point: NSPoint) -> usize {
            0
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command_by_selector(&self, selector: Sel) {
            if state_marked().is_some() {
                return;
            }
            let shift = STATE
                .with(|slot| slot.borrow().as_ref().map(|s| s.last_key_shift))
                .unwrap_or(false);
            let mapped = if selector == sel!(insertNewline:)
                || selector == sel!(insertNewlineIgnoringFieldEditor:)
            {
                Some((LogicalKey::Enter, shift))
            } else if selector == sel!(cancelOperation:) {
                Some((LogicalKey::Escape, false))
            } else if selector == sel!(deleteBackward:) || selector == sel!(deleteForward:) {
                Some((LogicalKey::Delete, false))
            } else if selector == sel!(moveLeft:) {
                Some((LogicalKey::ArrowLeft, false))
            } else if selector == sel!(moveRight:) {
                Some((LogicalKey::ArrowRight, false))
            } else if selector == sel!(moveUp:) {
                Some((LogicalKey::ArrowUp, false))
            } else if selector == sel!(moveDown:) {
                Some((LogicalKey::ArrowDown, false))
            } else if selector == sel!(moveToBeginningOfLine:)
                || selector == sel!(moveToBeginningOfDocument:)
            {
                Some((LogicalKey::Home, false))
            } else if selector == sel!(moveToEndOfLine:)
                || selector == sel!(moveToEndOfDocument:)
            {
                Some((LogicalKey::End, false))
            } else if selector == sel!(insertTab:) {
                Some((LogicalKey::Tab, false))
            } else if selector == sel!(insertBacktab:) {
                Some((LogicalKey::Tab, true))
            } else {
                None
            };
            if let Some((key, shift)) = mapped {
                dispatch_input(self, InputEvent::Key { key, shift });
            }
        }
    }
);

// 自定义覆盖窗:borderless NSWindow 默认不能成为 key window;放行 key/main 并禁止
// AppKit 把全屏框钳到菜单栏下。直接继承 NSWindow（不再使用 floating NSPanel），
// 确保 macOS TSM/IMK 中文输入法上下文与候选窗稳定绑定。
define_class!(
    // SAFETY: superclass 是 NSWindow;放行 key/main,并禁止 AppKit 把全屏框钳到菜单栏下.
    #[unsafe(super(NSWindow))]
    #[name = "CropmarkSelectionKeyWindow"]
    #[thread_kind = MainThreadOnly]
    struct KeyWindow;

    impl KeyWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }

        #[unsafe(method(constrainFrameRect:toScreen:))]
        fn constrain_frame_rect_to_screen(
            &self,
            frame_rect: NSRect,
            _screen: Option<&NSScreen>,
        ) -> NSRect {
            frame_rect
        }
    }
);

/// 主线程进入上限(ADR-17):主 run loop 长时间不执行派发任务时返回明确错误,
/// 由会话层进入错误窗并可重试,而不是永久挂起。
const MAIN_THREAD_ENTRY_TIMEOUT: Duration = Duration::from_secs(10);
/// 吸附结果轮询间隔。检测在 worker 上,主线程只取走已经完成的结果。
const SNAP_POLL_INTERVAL: f64 = 1.0 / 60.0;

/// GCD 主队列回调里跑嵌套 `nextEventMatchingMask` 会重入
/// `dispatch_main_queue_drain`,在 macOS 上把主线程打满并卡住选区。
/// 必须把壳挂到主 **run loop** 上,让它在 NSApp 正常事件循环里启动。
fn schedule_on_main_run_loop(work: extern "C" fn(*mut c_void), context: *mut c_void) {
    let Some(rl) = CFRunLoop::main() else {
        work(context);
        return;
    };
    struct SendPtr(*mut c_void);
    unsafe impl Send for SendPtr {}
    let ptr = SendPtr(context);
    let block = RcBlock::new(move || work(ptr.0));
    let block: &DynBlock<dyn Fn()> = &block;
    let mode = unsafe { kCFRunLoopCommonModes }.map(|mode| mode as &CFType);
    unsafe { rl.perform_block(mode, Some(block)) };
    rl.wake_up();
}

fn schedule_boxed(work: Box<dyn FnOnce() + Send>) {
    let context = Box::into_raw(Box::new(work));
    schedule_on_main_run_loop(run_boxed, context as *mut c_void);
}

extern "C" fn run_boxed(context: *mut c_void) {
    if context.is_null() {
        return;
    }
    let work = unsafe { Box::from_raw(context as *mut Box<dyn FnOnce() + Send>) };
    work();
}

/// 选区壳抢走前台之前的应用。长截图要把焦点还回去,否则滚轮打在本进程上,页面不动。
static PRE_CAPTURE_PID: AtomicI32 = AtomicI32::new(0);
static RESTORE_GEN: AtomicU64 = AtomicU64::new(0);
/// 长截图控制窗。范围框盖住全屏后,靠它再排到范围框前面。
static SCROLL_CONTROL: AtomicUsize = AtomicUsize::new(0);

pub fn remember_front_application() {
    let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
        return;
    };
    let pid = front.processIdentifier();
    let self_pid = NSRunningApplication::currentApplication().processIdentifier();
    if pid <= 0 || pid == self_pid {
        return;
    }
    PRE_CAPTURE_PID.store(pid, Ordering::SeqCst);
}

/// 会话结束:作废尚未执行的还焦,避免预览打开后把焦点抢走。
pub fn disarm_scroll_focus_restore() {
    RESTORE_GEN.fetch_add(1, Ordering::SeqCst);
    SCROLL_CONTROL.store(0, Ordering::SeqCst);
}

pub fn restore_scroll_focus() {
    let gen = RESTORE_GEN.load(Ordering::SeqCst);
    if MainThreadMarker::new().is_some() {
        restore_scroll_focus_now(gen);
    } else {
        schedule_boxed(Box::new(move || restore_scroll_focus_now(gen)));
    }
    // 控制窗 show / 网页加载可能晚一拍才把本进程变成前台。再还一次。
    let _ = std::thread::Builder::new()
        .name("cropmark-scroll-focus".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(350));
            schedule_boxed(Box::new(move || restore_scroll_focus_now(gen)));
        });
}

pub fn raise_scroll_control() {
    if MainThreadMarker::new().is_some() {
        raise_scroll_control_now();
        return;
    }
    schedule_boxed(Box::new(raise_scroll_control_now));
}

fn raise_scroll_control_now() {
    let raw = SCROLL_CONTROL.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let ns = unsafe { &*(raw as *const NSWindow) };
    ns.setHidesOnDeactivate(false);
    ns.setLevel((kCGScreenSaverWindowLevel as isize).saturating_add(2));
    ns.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            .union(NSWindowCollectionBehavior::FullScreenAuxiliary),
    );
    ns.orderFrontRegardless();
}

fn restore_scroll_focus_now(gen: u64) {
    if RESTORE_GEN.load(Ordering::SeqCst) != gen {
        return;
    }
    raise_scroll_control_now();
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    // 壳把策略改成 Regular 才能盖住其它应用。还焦时保持 Regular,只把激活让出去,
    // 范围框和控制窗才不会跟着缩回托盘后面。
    let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let pid = PRE_CAPTURE_PID.load(Ordering::SeqCst);
    let current = NSRunningApplication::currentApplication();
    if pid > 0 && pid != current.processIdentifier() {
        if let Some(target) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            let _ = target.unhide();
            app.yieldActivationToApplication(&target);
            let activated =
                target.activateFromApplication_options(&current, NSApplicationActivationOptions(0));
            if !activated && !activate_ignoring_others(&target) {
                app.deactivate();
            }
            return;
        }
    }
    app.deactivate();
}

#[allow(deprecated)]
fn activate_ignoring_others(target: &NSRunningApplication) -> bool {
    target.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps)
}

/// 控制窗置顶但不抢走键盘焦点,并把焦点还给截图前的应用。
pub fn show_scroll_control_unfocused(window: *mut c_void) {
    if !window.is_null() {
        SCROLL_CONTROL.store(window as usize, Ordering::SeqCst);
    }
    restore_scroll_focus();
}

/// 当前壳的关闭代际(stale 重置/超时兜底):从任意线程递增,泵在下一轮迭代取消。
/// 用代际而不是布尔标志:旧壳的收尾不会清除新壳的待关闭状态(评审 P3)。
static SHELL_CLOSE_EPOCH: AtomicU64 = AtomicU64::new(0);
/// 每次 `start_shell` 分配的递增会话 id，防止旧会话后台懒加载结果回写新会话。
static SHELL_SESSION_SEQ: AtomicU64 = AtomicU64::new(0);
static SHELL_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 请求关闭当前选区壳(线程安全,可从任意线程调用):递增关闭代际并经
/// 主队列唤醒 AppKit 事件泵;泵退出后旧结果由会话层代际校验丢弃(ADR-16)。
pub fn shell_is_active() -> bool {
    SHELL_ACTIVE.load(Ordering::SeqCst)
}

pub fn request_shell_close() {
    SHELL_CLOSE_EPOCH.fetch_add(1, Ordering::SeqCst);
    schedule_on_main_run_loop(finish_shell_if_needed_entry, std::ptr::null_mut());
}

extern "C" fn finish_shell_if_needed_entry(_context: *mut c_void) {
    finish_shell_if_needed();
}

/// 派发到主线程所需的最小屏幕几何(Copy,供 'static 闭包携带)。
#[derive(Debug, Clone, Copy)]
struct ShellGeometry {
    logical_x: i32,
    logical_y: i32,
    logical_width: u32,
    logical_height: u32,
    scale: f64,
    /// 冻结帧 DPI 缩放(frame.scale):十字光标按它重建。
    frame_scale: f64,
    /// 帧左上角的屏幕物理像素,供吸附上下文使用。
    physical_x: i32,
    physical_y: i32,
}

/// 驱动一次原生覆盖层会话(区域/窗口/整帧工作区):在指针所在屏创建
/// 无边框置顶窗并泵事件直到终态。可在任意线程调用;非主线程时整体派发到
/// 主线程执行,进入主线程有界超时。
pub fn pick_workspace(
    frame: &Frame,
    monitor: &MonitorGeom,
    request: WorkspaceRequest,
    flags: FeatureFlags,
    annotation_options: AnnotationOptions,
    hooks: ShellHooks,
) -> Result<WorkspaceOutcome, CaptureError> {
    let composer = Composer::new(frame)?.with_workspace_fixed(request.mode.is_fixed());
    let (frame_w, frame_h) = composer.size();
    let width = frame_w.min(monitor.physical_width).max(1) as i32;
    let height = frame_h.min(monitor.physical_height).max(1) as i32;
    let bytes = frame.rgba.len();
    let canvas = Canvas {
        engine: SelectionEngine::new(width as u32, height as u32, flags)
            .with_scale(frame.scale)
            .with_workspace(request)
            .with_annotation_options(annotation_options)
            // R7:元素级吸附(窗口/控件命中栈);平台检测不可用时 provider
            // 返回空栈,仅自由框选。
            .with_snap(
                crate::capture::snap::platform_provider(),
                crate::capture::snap::SnapContext::new(
                    (monitor.physical_x, monitor.physical_y),
                    (monitor.logical_x, monitor.logical_y),
                    frame.scale,
                ),
            ),
        composer,
        scratch: vec![0; bytes],
        present_buf: Vec::new(),
        width,
        height,
        last_scene: None,
    };
    let geometry = ShellGeometry {
        logical_x: monitor.logical_x,
        logical_y: monitor.logical_y,
        logical_width: monitor.logical_width,
        logical_height: monitor.logical_height,
        scale: if monitor.scale.is_finite() && monitor.scale > 0.0 {
            monitor.scale
        } else {
            1.0
        },
        frame_scale: frame.scale,
        physical_x: monitor.physical_x,
        physical_y: monitor.physical_y,
    };
    // 选区壳必须在主线程建窗,但不能在主线程(或 GCD/runloop 回调里)
    // 嵌套 nextEventMatchingMask:macOS 27 上会把主线程打满并卡住。
    // 生产路径在 spawn_blocking 上等待;主线程只负责建窗和收事件。
    if MainThreadMarker::new().is_some() {
        return Err(CaptureError::api("error.capture.shell_main_thread"));
    }
    run_on_main_thread(canvas, geometry, hooks)
}

fn timing_enabled() -> bool {
    std::env::var_os("CROPMARK_CAPTURE_TIMING").is_some()
}

/// 主线程任务:画布/几何/回调经主队列移交,结果经 mpsc 回传,Box 由入口释放。
struct MainThreadJob {
    canvas: Option<Canvas>,
    geometry: ShellGeometry,
    hooks: ShellHooks,
    abandoned: Arc<AtomicBool>,
    started: Sender<()>,
    done: Sender<Result<WorkspaceOutcome, CaptureError>>,
}

/// 经主 run loop 异步派发并有界等待"已进入主线程"(ADR-17);壳的真正执行时间由
/// 用户交互决定,只有进入这一跳受 `MAIN_THREAD_ENTRY_TIMEOUT` 限制。
/// 超时返回明确错误;迟到的任务据 `abandoned` 跳过,已开始的壳由泵自行退出。
fn run_on_main_thread(
    canvas: Canvas,
    geometry: ShellGeometry,
    hooks: ShellHooks,
) -> Result<WorkspaceOutcome, CaptureError> {
    let abandoned = Arc::new(AtomicBool::new(false));
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<Result<WorkspaceOutcome, CaptureError>>();
    let job = Box::new(MainThreadJob {
        canvas: Some(canvas),
        geometry,
        hooks,
        abandoned: abandoned.clone(),
        started: started_tx,
        done: done_tx,
    });
    schedule_on_main_run_loop(main_thread_entry, Box::into_raw(job).cast::<c_void>());
    if timing_enabled() {
        eprintln!("Cropmark macos shell: dispatched to main run loop");
    }
    match started_rx.recv_timeout(MAIN_THREAD_ENTRY_TIMEOUT) {
        Ok(()) => {}
        Err(RecvTimeoutError::Timeout) => {
            abandoned.store(true, Ordering::SeqCst);
            // 若任务恰已开始执行,递增代际让泵在下一轮退出,不把面板留在屏幕上。
            request_shell_close();
            if timing_enabled() {
                eprintln!(
                    "Cropmark macos shell: main-thread entry timeout after {MAIN_THREAD_ENTRY_TIMEOUT:?}"
                );
            }
            return Err(CaptureError::timeout(
                "error.capture.shell_entry_timeout",
                "error.capture.timeout_hint",
            ));
        }
        Err(RecvTimeoutError::Disconnected) => {
            return Err(CaptureError::api("error.capture.shell_main_thread"));
        }
    }
    match done_rx.recv() {
        Ok(result) => result,
        Err(_) => Err(CaptureError::api("error.capture.shell_main_thread")),
    }
}

/// 主 run loop 入口:只建窗并挂本地事件监听,立刻返回把主线程还给 NSApp。
/// 终态由事件监听/视图回调里的 `finish_shell_if_needed` 送回等待方。
extern "C" fn main_thread_entry(context: *mut c_void) {
    let mut job = unsafe { Box::from_raw(context as *mut MainThreadJob) };
    let done = job.done.clone();
    let abandoned = job.abandoned.clone();
    let result = catch_unwind(AssertUnwindSafe(|| {
        if abandoned.load(Ordering::SeqCst) {
            return Ok(false);
        }
        if job.started.send(()).is_err() {
            return Ok(false);
        }
        let canvas = job.canvas.take().expect("main thread job canvas");
        let mtm = MainThreadMarker::new().expect("run loop 任务应在主线程运行");
        start_shell(
            mtm,
            canvas,
            job.geometry,
            job.hooks,
            job.abandoned.clone(),
            job.done.clone(),
        )
        .map(|()| true)
    }));
    match result {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => {}
        Ok(Err(error)) => {
            let _ = done.send(Err(error));
        }
        Err(_) => {
            let _ = done.send(Err(CaptureError::api("error.capture.shell_panic")));
        }
    }
}

fn start_shell(
    mtm: MainThreadMarker,
    canvas: Canvas,
    geometry: ShellGeometry,
    hooks: ShellHooks,
    abandoned: Arc<AtomicBool>,
    done: Sender<Result<WorkspaceOutcome, CaptureError>>,
) -> Result<(), CaptureError> {
    let close_baseline = SHELL_CLOSE_EPOCH.load(Ordering::SeqCst);
    let session_id = SHELL_SESSION_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let timing = timing_enabled();
    if timing {
        eprintln!(
            "Cropmark macos shell: entered main thread logical={}x{} scale={} epoch={close_baseline}",
            geometry.logical_width, geometry.logical_height, geometry.scale
        );
    }
    if abandoned.load(Ordering::SeqCst) {
        if timing {
            eprintln!("Cropmark macos shell: abandoned before window creation");
        }
        let _ = done.send(Ok(WorkspaceOutcome::Region(RegionOutcome::Cancelled)));
        return Ok(());
    }
    let frame = screen_frame_for(mtm, &geometry);
    let app = NSApplication::sharedApplication(mtm);
    // 必须在激活本进程之前记下前台应用,长截图结束选区后才能把滚轮还回去。
    remember_front_application();
    let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.activate();
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let view = unsafe { create_selection_view(mtm, frame.size) };
    let window = unsafe { create_key_window(mtm, frame)? };
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            .union(NSWindowCollectionBehavior::FullScreenAuxiliary),
    );
    window.setAcceptsMouseMovedEvents(true);
    window.setIgnoresMouseEvents(false);
    window.setOpaque(true);
    window.setHasShadow(false);
    window.setHidesOnDeactivate(false);
    window.setLevel(overlay_window_level(false));
    let content_view: &NSView = &view;
    window.setContentView(Some(content_view));
    window.setFrame_display(frame, true);
    dual_crosshair_cursor(geometry.frame_scale).set();
    STATE.with(|slot| {
        *slot.borrow_mut() = Some(ShellState {
            hooks,
            canvas,
            scale: geometry.scale,
            frame_scale: geometry.frame_scale,
            frame_x: frame.origin.x,
            frame_y: frame.origin.y,
            frame_h: frame.size.height,
            image: None,
            dirty: false,
            outcome: None,
            window_outcome: None,
            timing,
            last_present_log: None,
            applied_cursor: Some(CursorKind::Crosshair),
            resize_cursors: ResizeCursors::default(),
            session_id,
            close_baseline,
            abandoned,
            marked: None,
            text_input_active: false,
            last_key_shift: false,
            windows_load_in_flight: false,
            window: None,
            view: None,
            monitor: None,
            done: Some(done),
            snap: None,
            snap_timer: None,
        });
    });
    STATE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            let point =
                read_mouse_seed(&view, state.canvas.width as f64, state.canvas.height as f64);
            // 必须在首帧合成前 seed。帧外/读失败保持 cursor_valid=false,
            // 合成器不在左上角画放大镜。种子不产生吸附请求,首帧因此也不等待命中。
            seed_engine_cursor(&mut state.canvas.engine, point);
            present(state, &view);
        }
    });
    window.orderFrontRegardless();
    window.makeKeyAndOrderFront(None);
    let responder: &NSResponder = &view;
    window.makeFirstResponder(Some(responder));
    view.display();
    STATE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.window = Some(window);
            state.view = Some(view);
        }
    });
    let monitor = install_input_monitor();
    STATE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.monitor = monitor;
        }
    });
    let frame_size = STATE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|state| state.canvas.engine.size())
            .unwrap_or((1, 1))
    });
    // 授权提示可能嵌套 run loop。若此时壳已被关掉,不要再把活动标志置回去。
    arm_snap_worker(geometry, frame_size);
    if STATE.with(|slot| slot.borrow().is_none()) {
        return Ok(());
    }
    SHELL_ACTIVE.store(true, Ordering::SeqCst);
    if timing {
        eprintln!("Cropmark macos shell: panel presented (event monitor, no nested pump)");
    }
    Ok(())
}

const INPUT_EVENT_MASK: NSEventMask = NSEventMask(
    NSEventMask::LeftMouseDown.0
        | NSEventMask::LeftMouseUp.0
        | NSEventMask::LeftMouseDragged.0
        | NSEventMask::RightMouseDown.0
        | NSEventMask::MouseMoved.0
        | NSEventMask::ScrollWheel.0
        | NSEventMask::KeyDown.0
        | NSEventMask::FlagsChanged.0,
);

fn install_input_monitor() -> Option<Retained<AnyObject>> {
    let block = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        // AppKit 回调不可 panic。先 clone 视图再放掉 STATE 借用,避免
        // route_input 里 borrow_mut 重入 RefCell 直接 abort。
        let handled = catch_unwind(AssertUnwindSafe(|| {
            let view =
                STATE.with(|slot| slot.borrow().as_ref().and_then(|state| state.view.clone()));
            view.map(|view| route_input(&view, unsafe { event.as_ref() }))
                .unwrap_or(false)
        }))
        .unwrap_or(false);
        if handled {
            std::ptr::null_mut()
        } else {
            event.as_ptr()
        }
    });
    let block: &DynBlock<dyn Fn(NonNull<NSEvent>) -> *mut NSEvent> = &block;
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(INPUT_EVENT_MASK, block) }
}

fn finish_shell_if_needed() {
    let ready = STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(state) = guard.as_mut() else {
            return false;
        };
        if should_cancel(
            state.outcome.is_some() || state.window_outcome.is_some(),
            state.abandoned.load(Ordering::SeqCst),
            state.close_baseline,
            SHELL_CLOSE_EPOCH.load(Ordering::SeqCst),
        ) {
            if state.timing {
                eprintln!("Cropmark macos shell: close requested (epoch/abandoned)");
            }
            state.outcome = Some(RegionOutcome::Cancelled);
        }
        state.outcome.is_some() || state.window_outcome.is_some()
    });
    if ready {
        // 不能在 NSEvent 监听/视图回调里同步 removeMonitor,否则 AppKit 会拆掉
        // 正在跑的 handler。下一圈 run loop 再收摊。
        schedule_on_main_run_loop(finish_shell_entry, std::ptr::null_mut());
    }
}

extern "C" fn finish_shell_entry(_context: *mut c_void) {
    finish_shell();
}

fn finish_shell() {
    let Some(mut state) = STATE.with(|slot| slot.borrow_mut().take()) else {
        return;
    };
    SHELL_ACTIVE.store(false, Ordering::SeqCst);
    if let Some(timer) = state.snap_timer.take() {
        stop_snap_timer(&timer);
    }
    // 先分离 worker,再清几何:卡住的 hit 不会在主线程被 join。
    drop(state.snap.take());
    crate::capture::snap::macos::end_session();
    if let Some(monitor) = state.monitor.take() {
        unsafe { NSEvent::removeMonitor(&monitor) };
    }
    if let Some(window) = state.window.take() {
        window.orderOut(None);
    }
    NSCursor::arrowCursor().set();
    let outcome = match state.window_outcome.take() {
        Some(window) => WorkspaceOutcome::Window(window),
        None => WorkspaceOutcome::Region(
            state.outcome.take().unwrap_or(RegionOutcome::Cancelled),
        ),
    };
    if state.timing {
        eprintln!("Cropmark macos shell: outcome={outcome:?}");
    }
    if let Some(done) = state.done.take() {
        let _ = done.send(Ok(outcome));
    }
}

/// 主线程准备几何与 AX 授权,再启动 worker 和结果定时器。
/// 授权提示若嵌套 run loop 并把壳关掉,这里不再把 worker 挂回去。
fn arm_snap_worker(geometry: ShellGeometry, frame: (u32, u32)) {
    let context = SnapContext::new(
        (geometry.physical_x, geometry.physical_y),
        (geometry.logical_x, geometry.logical_y),
        geometry.frame_scale,
    );
    crate::capture::snap::macos::prepare_session(context.logical_origin);
    if STATE.with(|slot| slot.borrow().is_none()) {
        crate::capture::snap::macos::end_session();
        return;
    }
    let worker = SnapWorker::spawn(FrameSnap::new(
        crate::capture::snap::platform_provider(),
        context,
        frame,
    ));
    let stored = STATE.with(|slot| {
        // RefCell 的 RefMut 必须活过整段借用:let-else 的临时值会在语句
        // 结束时释放,留给后文的是悬垂借用(macOS CI 的 E0716)。
        let mut guard = slot.borrow_mut();
        let Some(state) = guard.as_mut() else {
            return false;
        };
        // worker 已能收请求。有效种子在这里入队;不 hit,也不把首帧拖住。
        submit_seeded_snap(&mut state.canvas.engine, Some(&worker));
        state.snap = Some(worker);
        true
    });
    if !stored {
        crate::capture::snap::macos::end_session();
        return;
    }
    let Some(timer) = install_snap_timer() else {
        return;
    };
    let orphan = STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(state) = guard.as_mut() else {
            return Some(timer);
        };
        state.snap_timer = Some(timer);
        None
    });
    if let Some(timer) = orphan {
        stop_snap_timer(&timer);
    }
}

fn install_snap_timer() -> Option<CFRetained<CFRunLoopTimer>> {
    let run_loop = CFRunLoop::main()?;
    let block = RcBlock::new(|_timer: *mut CFRunLoopTimer| {
        poll_snap_results();
    });
    let block: &DynBlock<dyn Fn(*mut CFRunLoopTimer)> = &block;
    let timer = unsafe {
        CFRunLoopTimer::with_handler(
            None,
            CFAbsoluteTimeGetCurrent() + SNAP_POLL_INTERVAL,
            SNAP_POLL_INTERVAL,
            0,
            0,
            Some(block),
        )
    }?;
    run_loop.add_timer(Some(&timer), unsafe { kCFRunLoopCommonModes });
    Some(timer)
}

fn stop_snap_timer(timer: &CFRunLoopTimer) {
    if let Some(run_loop) = CFRunLoop::main() {
        run_loop.remove_timer(Some(timer), unsafe { kCFRunLoopCommonModes });
    }
    timer.invalidate();
}

/// 定时器回调:不阻塞。有新命中才重绘。
fn poll_snap_results() {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let view = STATE.with(|slot| slot.borrow().as_ref().and_then(|state| state.view.clone()));
        let Some(view) = view else {
            return;
        };
        STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if apply_engine_snap(&mut state.canvas.engine, state.snap.as_ref()) {
                present(state, &view);
                state.dirty = false;
            }
        });
    }));
}

/// 把首帧前的有效指针交给 worker。`seed_cursor` 只写放大镜坐标。
/// worker 还不存在或光标无效时直接返回,避免把未知的 `(0,0)` 入队。
/// 主线程不调用 provider,也不等待命中。
fn submit_seeded_snap(engine: &mut SelectionEngine, worker: Option<&SnapWorker>) {
    if worker.is_none() || !engine.cursor_valid() {
        return;
    }
    let (x, y) = engine.cursor();
    let _ = engine.handle_event(InputEvent::PointerMove { x, y });
    submit_engine_snap(engine, worker);
}

/// 取走引擎刚记下的请求并交给 worker。没有 worker 时把请求留在引擎里。
fn submit_engine_snap(engine: &mut SelectionEngine, worker: Option<&SnapWorker>) {
    let Some(worker) = worker else {
        return;
    };
    if let Some(request) = engine.take_snap_request() {
        worker.submit(request);
    }
}

/// 非阻塞地取走已完成结果。代际或光标不匹配时由引擎丢弃。
fn apply_engine_snap(engine: &mut SelectionEngine, worker: Option<&SnapWorker>) -> bool {
    let Some(worker) = worker else {
        return false;
    };
    let mut changed = false;
    for _ in 0..8 {
        let Some(result) = worker.poll() else {
            break;
        };
        changed |= engine.apply_snap_result(result);
    }
    changed
}

/// 按捕获时的逻辑几何匹配 NSScreen;不一致时按 monitor 逻辑值直接构造
/// (AppKit 全局坐标与 SCK 层报告的 MinX/MinY 同基)。
fn screen_frame_for(mtm: MainThreadMarker, geometry: &ShellGeometry) -> NSRect {
    let fallback = NSRect {
        origin: NSPoint {
            x: geometry.logical_x as f64,
            y: geometry.logical_y as f64,
        },
        size: NSSize {
            width: geometry.logical_width as f64,
            height: geometry.logical_height as f64,
        },
    };
    for screen in NSScreen::screens(mtm).to_vec() {
        let frame = screen.frame();
        let matched = frame.origin.x.round() as i32 == geometry.logical_x
            && frame.origin.y.round() as i32 == geometry.logical_y
            && frame.size.width.round() as u32 == geometry.logical_width
            && frame.size.height.round() as u32 == geometry.logical_height;
        if matched {
            return frame;
        }
    }
    fallback
}

unsafe fn create_selection_view(mtm: MainThreadMarker, size: NSSize) -> Retained<SelectionView> {
    let allocated = mtm.alloc::<SelectionView>().set_ivars(());
    let frame = NSRect {
        origin: NSPoint { x: 0.0, y: 0.0 },
        size,
    };
    msg_send![super(allocated), initWithFrame: frame]
}

unsafe fn create_key_window(
    mtm: MainThreadMarker,
    content_rect: NSRect,
) -> Result<Retained<KeyWindow>, CaptureError> {
    let allocated = mtm.alloc::<KeyWindow>().set_ivars(());
    // R8: 仅使用 Borderless（配合 canBecomeKeyWindow + Regular 激活），
    // 确保 macOS TSM/IMK 输入法上下文稳定绑定到本覆盖层。
    let style = NSWindowStyleMask::Borderless;
    let window: Retained<KeyWindow> = msg_send![super(allocated),
        initWithContentRect: content_rect,
        styleMask: style,
        backing: NSBackingStoreType::Buffered,
        defer: false];
    Ok(window)
}

/// 非文本输入态使用屏保级覆盖菜单栏与 Dock；进入文本输入态（文字标注或
/// 窗口速搜抽屉）时降级至 `kCGFloatingWindowLevel`，确保系统拼音/双拼与
/// 搜狗、微信、鼠须管等第三方输入法候选栏（status / popup 层级）不被覆盖层遮挡。
fn overlay_window_level(accepts_text_input: bool) -> isize {
    if accepts_text_input {
        kCGFloatingWindowLevel as isize
    } else {
        kCGScreenSaverWindowLevel as isize
    }
}

/// 仅处理发往本覆盖层窗口（或无窗口归属）的事件；绝不截获系统/第三方输入法候选窗的点击与按键。
fn event_targets_overlay(event_window_number: isize, overlay_window_number: Option<isize>) -> bool {
    match overlay_window_number {
        Some(target) if event_window_number != 0 => event_window_number == target,
        _ => true,
    }
}

/// 文本输入态下，本地事件监听放行非组合快捷键的 KeyDown，交由标准 AppKit
/// `NSWindow.sendEvent:` → `SelectionView::keyDown:` → `NSTextInputContext`
/// 驱动 IMK；明确控制快捷键（Cmd/Ctrl+K/C/S/Z/Y）仍由监听拦截避免双分发。
fn should_monitor_passthrough_key(
    accepts_text_input: bool,
    code: u16,
    shift: bool,
    command: bool,
) -> bool {
    if !accepts_text_input {
        return false;
    }
    if command && shortcut_key(code, shift).is_some() {
        return false;
    }
    true
}

/// 确保覆盖层窗口处于 Key Window 且 `SelectionView` 为第一响应者，激活 IMK 输入上下文。
fn ensure_overlay_key_and_responder(view: &SelectionView, activate_ime: bool) {
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        if !app.isActive() {
            app.activate();
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
    }
    if let Some(window) = view.window() {
        if !window.isKeyWindow() {
            window.makeKeyAndOrderFront(None);
        }
        let responder: &NSResponder = view;
        let already_first = window
            .firstResponder()
            .is_some_and(|first| std::ptr::eq(&*first as *const NSResponder, responder));
        if !already_first {
            window.makeFirstResponder(Some(responder));
        }
    }
    if activate_ime {
        if let Some(ctx) = view.inputContext() {
            let is_current = MainThreadMarker::new()
                .and_then(NSTextInputContext::currentInputContext)
                .is_some_and(|current| std::ptr::eq(&*current, &*ctx));
            if !is_current {
                ctx.activate();
            }
            ctx.invalidateCharacterCoordinates();
        }
    }
}

/// 同步文本输入态对应的窗口层级与 IMK 输入上下文；调用 AppKit 前先释放 STATE 借用。
fn sync_text_input_mode(view: &SelectionView) {
    let transition = STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;
        let accepts = state.canvas.engine.accepts_text_input();
        let changed = state.text_input_active != accepts;
        state.text_input_active = accepts;
        if !accepts {
            state.marked = None;
        }
        Some((accepts, changed, state.window.clone()))
    });
    let Some((accepts, changed, window)) = transition else {
        return;
    };
    if changed {
        if let Some(window) = window {
            window.setLevel(overlay_window_level(accepts));
        }
        if accepts {
            ensure_overlay_key_and_responder(view, true);
        } else if let Some(ctx) = view.inputContext() {
            ctx.discardMarkedText();
        }
    } else if accepts {
        if let Some(ctx) = view.inputContext() {
            ctx.invalidateCharacterCoordinates();
        }
    }
}

/// 丢弃当前 IME 组合串并通知 IMK（鼠标点击外部或退出文本输入时调用）。
fn discard_marked_text_on_view(view: &SelectionView) {
    let had_marked = with_shell_state(|state| state.marked.take().is_some()).unwrap_or(false);
    if had_marked {
        with_shell_state(|state| {
            let _ = state
                .canvas
                .engine
                .handle_event(InputEvent::Composition(String::new()));
        });
        if let Some(ctx) = view.inputContext() {
            ctx.discardMarkedText();
            ctx.invalidateCharacterCoordinates();
        }
    }
}

/// 泵的取消判定:已有终态不覆盖;派发方放弃(主线程进入超时)或关闭代际
/// 相对启动基线发生变化即取消。基线在壳启动时记录,旧壳退出不会清除新壳的
/// 待关闭状态(评审 P3);两种来源都可从任意线程置位。
fn should_cancel(outcome_set: bool, abandoned: bool, baseline: u64, current_epoch: u64) -> bool {
    !outcome_set && (abandoned || current_epoch != baseline)
}

fn sync_modifiers_from_event(view: &SelectionView, event: &NSEvent) {
    let flags = event.modifierFlags();
    let shift = flags.contains(NSEventModifierFlags::Shift);
    let ctrl = flags.intersects(NSEventModifierFlags::Command.union(NSEventModifierFlags::Control));
    let alt = flags.contains(NSEventModifierFlags::Option);
    dispatch_input(view, InputEvent::ModifiersChanged { shift, ctrl, alt });
}

/// 消费鼠标/键盘并交给引擎;返回 true 表示已处理,调用方不再 sendEvent(避免双分发).
fn route_input(view: &SelectionView, event: &NSEvent) -> bool {
    let overlay_win_num = view.window().map(|w| w.windowNumber());
    if !event_targets_overlay(event.windowNumber(), overlay_win_num) {
        return false;
    }
    let ty = event.r#type();
    if ty == NSEventType::FlagsChanged {
        sync_modifiers_from_event(view, event);
        return false;
    } else if ty == NSEventType::MouseMoved
        || ty == NSEventType::LeftMouseDragged
        || ty == NSEventType::RightMouseDragged
    {
        sync_modifiers_from_event(view, event);
        forward_mouse(view, event, MouseInput::Move);
        true
    } else if ty == NSEventType::LeftMouseDown {
        sync_modifiers_from_event(view, event);
        let accepts = STATE.with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|state| state.canvas.engine.accepts_text_input())
                .unwrap_or(false)
        });
        ensure_overlay_key_and_responder(view, accepts);
        forward_mouse(view, event, MouseInput::LeftDown);
        true
    } else if ty == NSEventType::LeftMouseUp {
        sync_modifiers_from_event(view, event);
        forward_mouse(view, event, MouseInput::LeftUp);
        true
    } else if ty == NSEventType::RightMouseDown {
        forward_mouse(view, event, MouseInput::RightDown);
        true
    } else if ty == NSEventType::ScrollWheel {
        // R7:滚轮在命中栈父子层级间切换高亮;引擎在无高亮时忽略。
        forward_mouse(view, event, MouseInput::Scroll);
        true
    } else if ty == NSEventType::KeyDown {
        sync_modifiers_from_event(view, event);
        let accepts_text_input = STATE.with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|state| state.canvas.engine.accepts_text_input())
                .unwrap_or(false)
        });
        let code = event.keyCode();
        let flags = event.modifierFlags();
        let shift = flags.contains(NSEventModifierFlags::Shift);
        let command =
            flags.intersects(NSEventModifierFlags::Command.union(NSEventModifierFlags::Control));
        if should_monitor_passthrough_key(accepts_text_input, code, shift, command) {
            ensure_overlay_key_and_responder(view, true);
            return false;
        }
        handle_shortcut_key(view, event);
        true
    } else {
        false
    }
}

#[derive(Debug, Clone, Copy)]
enum MouseInput {
    Move,
    LeftDown,
    LeftUp,
    RightDown,
    /// R7:滚轮(层级切换);不携带指针位置,延迟到引擎当前光标消费。
    Scroll,
}

fn forward_mouse(view: &SelectionView, event: &NSEvent, kind: MouseInput) {
    if matches!(kind, MouseInput::LeftDown) {
        discard_marked_text_on_view(view);
    }
    let input = match kind {
        // 向上滚(父级方向)为正,与 Windows WM_MOUSEWHEEL 语义一致。
        MouseInput::Scroll => InputEvent::Wheel {
            delta: wheel_delta(event.scrollingDeltaY()),
        },
        _ => {
            let (x, y) = event_point(view, event);
            match kind {
                MouseInput::Move => InputEvent::PointerMove { x, y },
                MouseInput::LeftDown => InputEvent::LeftDown { x, y },
                MouseInput::LeftUp => InputEvent::LeftUp { x, y },
                MouseInput::RightDown => InputEvent::RightDown { x, y },
                MouseInput::Scroll => unreachable!("scroll handled above"),
            }
        }
    };
    dispatch_input(view, input);
}

/// 引擎只消费滚动方向;精细触控板增量不能被 round 丢成 0。
fn wheel_delta(delta: f64) -> i32 {
    if !delta.is_finite() || delta == 0.0 {
        0
    } else if delta > 0.0 {
        1
    } else {
        -1
    }
}

/// 全局 `mouseLocation`(主屏左下、Y 向上)→ 引擎像素(左上、Y 向下)。
///
/// 指针先换成相对选区窗 frame 的点,再按视图 backing 尺寸换成 backing 像素,
/// 最后走 `geometry::backing_to_engine`。backing 与引擎尺寸可以不同
/// (2x 视图、1x 抓屏),所以不能把局部点硬乘 monitor.scale。
/// 无边框内容视图铺满窗框时,这与 `event_point` 的 backing 换算一致。
/// 指针在 frame 外、任一输入非有限、或 frame/backing/引擎尺寸无效时返回 None。
fn map_mouse_location_to_engine(
    mouse_x: f64,
    mouse_y: f64,
    frame_x: f64,
    frame_y: f64,
    frame_w: f64,
    frame_h: f64,
    backing_w: f64,
    backing_h: f64,
    engine_w: f64,
    engine_h: f64,
) -> Option<(i32, i32)> {
    let values = [
        mouse_x, mouse_y, frame_x, frame_y, frame_w, frame_h, backing_w, backing_h, engine_w,
        engine_h,
    ];
    if values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    if frame_w <= 0.0
        || frame_h <= 0.0
        || backing_w <= 0.0
        || backing_h <= 0.0
        || engine_w <= 0.0
        || engine_h <= 0.0
    {
        return None;
    }
    let local_x = mouse_x - frame_x;
    let local_y = mouse_y - frame_y;
    // 右/上边界仍算本帧(顶边/右缘指针要 seed);再出去才是邻屏或屏外。
    if local_x < 0.0 || local_y < 0.0 || local_x > frame_w || local_y > frame_h {
        return None;
    }
    let backing_x = local_x / frame_w * backing_w;
    let backing_y = local_y / frame_h * backing_h;
    Some(geometry::backing_to_engine(
        backing_x, backing_y, backing_w, backing_h, engine_w, engine_h,
    ))
}

/// 首帧 present 前读指针。视图还没挂上窗口、backing 无效或指针不在本帧时不 seed。
fn read_mouse_seed(view: &SelectionView, engine_w: f64, engine_h: f64) -> Option<(i32, i32)> {
    let window = view.window()?;
    let frame = window.frame();
    let mouse = NSEvent::mouseLocation();
    let backing = view.convertSizeToBacking(view.bounds().size);
    map_mouse_location_to_engine(
        mouse.x,
        mouse.y,
        frame.origin.x,
        frame.origin.y,
        frame.size.width,
        frame.size.height,
        backing.width,
        backing.height,
        engine_w,
        engine_h,
    )
}

/// `None` 保持光标无效(不把未知指针钳进帧内)。
fn seed_engine_cursor(engine: &mut SelectionEngine, point: Option<(i32, i32)>) {
    if let Some((x, y)) = point {
        engine.seed_cursor(x, y);
    }
}

/// 事件→引擎像素:先把窗口点转到视图 backing,再按抓屏缓冲尺寸映射。
/// 不能用 monitor.scale 硬乘——1x 抓屏配 2x 换算会让选区偏到两倍位置。
fn event_point(view: &SelectionView, event: &NSEvent) -> (i32, i32) {
    let (engine_w, engine_h) = STATE
        .with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|state| (state.canvas.width as f64, state.canvas.height as f64))
        })
        .unwrap_or((1.0, 1.0));
    let in_view = if event.windowNumber() != 0 {
        view.convertPoint_fromView(event.locationInWindow(), None)
    } else if let Some(window) = view.window() {
        let frame = window.frame();
        let screen = NSEvent::mouseLocation();
        view.convertPoint_fromView(
            NSPoint {
                x: screen.x - frame.origin.x,
                y: screen.y - frame.origin.y,
            },
            None,
        )
    } else {
        NSPoint { x: 0.0, y: 0.0 }
    };
    let backing = view.convertPointToBacking(in_view);
    let backing_size = view.convertSizeToBacking(view.bounds().size);
    geometry::backing_to_engine(
        backing.x,
        backing.y,
        backing_size.width,
        backing_size.height,
        engine_w,
        engine_h,
    )
}

/// 把一次输入事件交给引擎并处理其输出;终态由 pump 读取 STATE 判定。
/// drawRect 可能经 view.display 重入,因此 STATE 借用在 present 前释放。
fn dispatch_input(view: &SelectionView, event: InputEvent) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let (dirty, cursor_changed) = STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(state) = guard.as_mut() else {
                return (false, false);
            };
            feed_event(state, event, view);
            let cursor_changed = push_cursor(state);
            (state.dirty, cursor_changed)
        });
        if cursor_changed {
            if let Some(window) = view.window() {
                window.invalidateCursorRectsForView(view);
            }
        }
        if dirty {
            // 交给 AppKit 合批到下一帧,避免每次 PointerMove 同步 display 打满 CPU。
            view.setNeedsDisplay(true);
            STATE.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.dirty = false;
                }
            });
        }
        sync_text_input_mode(view);
        finish_shell_if_needed();
    }));
}

/// 当前形态对应的系统光标。resize 用 SF Symbol,符号不可用时退回双色十字。
fn cursor_image(state: &mut ShellState, kind: CursorKind) -> Retained<NSCursor> {
    let frame_scale = state.frame_scale;
    match kind {
        CursorKind::Crosshair => dual_crosshair_cursor(frame_scale),
        CursorKind::OpenHand => NSCursor::openHandCursor(),
        CursorKind::ClosedHand => NSCursor::closedHandCursor(),
        CursorKind::Arrow => NSCursor::arrowCursor(),
        resize => state
            .resize_cursors
            .get(resize)
            .unwrap_or_else(|| dual_crosshair_cursor(frame_scale)),
    }
}

fn current_cursor_kind(state: &ShellState) -> CursorKind {
    let engine = &state.canvas.engine;
    let (x, y) = engine.cursor();
    cursor_kind(engine.cursor_for(x, y), engine.state())
}

/// 供 `resetCursorRects` 登记。无活动壳时返回 None。
fn cursor_image_for_active_state() -> Option<Retained<NSCursor>> {
    STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;
        let kind = current_cursor_kind(state);
        Some(cursor_image(state, kind))
    })
}

/// 按当前形态设置光标。形态未变也调用 `set`,避免 AppKit 在选区外移动时把十字换掉。
/// 返回形态是否变化,供调用方刷新光标矩形。光标切换不影响选择/确认/取消。
fn push_cursor(state: &mut ShellState) -> bool {
    let kind = current_cursor_kind(state);
    let changed = state.applied_cursor != Some(kind);
    state.applied_cursor = Some(kind);
    cursor_image(state, kind).set();
    changed
}

/// 与 Windows 壳同构的 EngineOutcome 处理:Redraw→重呈现、
/// Confirmed→Preview、Cancelled→取消、Action→会话侧完成或复制色值。
fn publish_notice(state: &mut ShellState) {
    if let Some(message) = state.canvas.engine.take_notice() {
        (state.hooks.notify)(&message);
    }
}

fn feed_event(state: &mut ShellState, event: InputEvent, view: &SelectionView) {
    if matches!(
        event,
        InputEvent::Key {
            key: LogicalKey::PasteAction,
            ..
        }
    ) && state.canvas.engine.accepts_text_input()
    {
        let composing = state
            .canvas
            .engine
            .preedit_text()
            .is_some_and(|preedit| !preedit.is_empty());
        if !composing {
            if let Some(text) = (state.hooks.read_clipboard_text)() {
                if !text.is_empty() {
                    feed_event(state, InputEvent::Text(text), view);
                }
            }
        }
        return;
    }
    let outcome = state.canvas.engine.handle_event(event);
    publish_notice(state);
    if let Some(enabled) = state.canvas.engine.take_window_shadow_change() {
        (state.hooks.set_window_shadow)(enabled);
    }
    if state.canvas.engine.take_pending_windows_load() && !state.windows_load_in_flight {
        let load_windows = state.hooks.load_windows;
        let session_id = state.session_id;
        let spawned = std::thread::Builder::new()
            .name("cropmark-macos-load-windows".into())
            .spawn(move || {
                let windows = catch_unwind(AssertUnwindSafe(load_windows)).unwrap_or_default();
                schedule_boxed(Box::new(move || {
                    apply_lazy_windows(session_id, windows);
                }));
            });
        if spawned.is_ok() {
            state.windows_load_in_flight = true;
        }
    }
    submit_engine_snap(&mut state.canvas.engine, state.snap.as_ref());
    match outcome {
        EngineOutcome::Redraw => {
            present(state, view);
        }
        EngineOutcome::WindowSelected(index) => {
            if let Some(request) = window_capture_request(&mut state.canvas.engine, index) {
                state.window_outcome = Some(request);
            }
        }
        EngineOutcome::Confirmed(rect) => {
            state.outcome = Some(RegionOutcome::Preview(
                rect,
                state.canvas.engine.annotations().to_vec(),
            ));
        }
        EngineOutcome::Cancelled => {
            state.outcome = Some(RegionOutcome::Cancelled);
        }
        EngineOutcome::Action(action) => match action {
            SelectionAction::Annotate => {
                if let Some(outcome) = annotate_outcome(&state.canvas.engine) {
                    state.outcome = Some(outcome);
                }
            }
            SelectionAction::Cancel => {
                // 引擎在菜单路径已把「取消」译为 Cancelled;此支仅为防御。
                state.outcome = Some(RegionOutcome::Cancelled);
            }
            SelectionAction::CopyColor => {
                copy_color_value(state);
            }
            // R1/R5:以当前选区开始长截图滚动会话,初始方向纵向。
            SelectionAction::LongCapture => {
                if let Some(rect) = state.canvas.engine.selection() {
                    state.outcome = Some(RegionOutcome::LongCapture(
                        rect,
                        state.canvas.engine.annotations().to_vec(),
                        CaptureAxis::default(),
                    ));
                }
            }
            // R3:以当前选区开始录制会话（非阻塞立即交由录屏就绪/倒计时流程处理）。
            SelectionAction::Recording => {
                if let Some(outcome) = recording_outcome(&state.canvas.engine) {
                    state.outcome = Some(outcome);
                }
            }
            // R2:取字提交区域,工作区覆盖层打开后自动进入取字。
            SelectionAction::Ocr => {
                if let Some(outcome) = ocr_outcome(&state.canvas.engine) {
                    state.outcome = Some(outcome);
                }
            }
            // R4:识别二维码提交区域,工作区覆盖层打开后自动开始本地识别。
            SelectionAction::Qr => {
                if let Some(outcome) = qr_outcome(&state.canvas.engine) {
                    state.outcome = Some(outcome);
                }
            }
            // 标注工具条动作由引擎内部消费,不会到达这里;防御性忽略。
            SelectionAction::Tool(_)
            | SelectionAction::Mode(_)
            | SelectionAction::Undo
            | SelectionAction::Redo
            | SelectionAction::Delete
            | SelectionAction::More => {}
            quiet => {
                if let (Some(rect), Some(action)) =
                    (state.canvas.engine.selection(), quiet_action_for(quiet))
                {
                    state.outcome = Some(RegionOutcome::Quiet(
                        rect,
                        action,
                        state.canvas.engine.annotations().to_vec(),
                    ));
                }
            }
        },
    }
}

/// 「标注」动作到壳结果的映射:引擎尚无选区时返回 None,会话继续等待。
fn annotate_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Annotate(rect, engine.annotations().to_vec()))
}

/// R2:「取字」动作到壳结果的映射;与「标注」同形,会话层据此置 pending_ocr。
fn ocr_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Ocr(rect, engine.annotations().to_vec()))
}

/// R4:「识别二维码」动作到壳结果的映射;会话层据此置 pending_qr。
fn qr_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Qr(rect, engine.annotations().to_vec()))
}

/// R3:「录屏」动作到壳结果的映射;会话层据此启动录制会话。
fn recording_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Recording(rect, engine.annotations().to_vec()))
}

/// 操作条/菜单动作到静默完成动作的映射;标注/取字/二维码/录屏/取消/复制色值
/// 与标注工具条动作不在此列。
fn quiet_action_for(action: SelectionAction) -> Option<QuietAction> {
    match action {
        SelectionAction::Copy => Some(QuietAction::Copy),
        SelectionAction::Save => Some(QuietAction::Save),
        SelectionAction::QuickSave => Some(QuietAction::QuickSave),
        SelectionAction::Pin => Some(QuietAction::Pin),
        SelectionAction::Annotate
        | SelectionAction::Ocr
        | SelectionAction::Qr
        | SelectionAction::Cancel
        | SelectionAction::CopyColor
        | SelectionAction::Tool(_)
        | SelectionAction::Mode(_)
        | SelectionAction::Undo
        | SelectionAction::Redo
        | SelectionAction::Delete
        | SelectionAction::LongCapture
        | SelectionAction::Recording
        | SelectionAction::More => None,
    }
}

/// C 键取色:按引擎光标与当前激活色值格式（HEX/RGB/HSL）采样并触发反馈。
fn copy_color_value(state: &mut ShellState) {
    let cursor = state.canvas.engine.cursor();
    if state.canvas.engine.ruler_active() {
        if let Some(readout) = state.canvas.composer.ruler_readout(
            cursor,
            state.canvas.engine.ruler_line(),
            state.canvas.engine.scale(),
        ) {
            (state.hooks.copy_color)(&readout, &readout);
        }
        return;
    }
    let pixel = state.canvas.composer.sample(cursor.0, cursor.1);
    let formatted = composer::format_color(pixel, state.canvas.engine.color_format());
    (state.hooks.copy_color)(&formatted, &formatted);
}

fn lazy_windows_session_matches(active_session_id: u64, request_session_id: u64) -> bool {
    active_session_id == request_session_id
}

fn apply_lazy_windows(
    session_id: u64,
    windows: Vec<crate::capture::selection::WorkspaceWindow>,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let view = STATE.with(|slot| slot.borrow().as_ref().and_then(|state| state.view.clone()));
        let Some(view) = view else {
            return;
        };
        let dirty = STATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(state) = guard.as_mut() else {
                return false;
            };
            if !lazy_windows_session_matches(state.session_id, session_id) {
                return false;
            }
            state.windows_load_in_flight = false;
            state.canvas.engine.set_workspace_windows(windows);
            present(state, &view);
            let dirty = state.dirty;
            state.dirty = false;
            dirty
        });
        if dirty {
            view.setNeedsDisplay(true);
        }
    }));
}

fn map_key_code(code: u16) -> Option<LogicalKey> {
    match code {
        KC_RETURN => Some(LogicalKey::Enter),
        KC_ESCAPE => Some(LogicalKey::Escape),
        KC_TAB => Some(LogicalKey::Tab),
        KC_SPACE => Some(LogicalKey::Space),
        KC_HOME => Some(LogicalKey::Home),
        KC_END => Some(LogicalKey::End),
        KC_LEFT => Some(LogicalKey::ArrowLeft),
        KC_UP => Some(LogicalKey::ArrowUp),
        KC_RIGHT => Some(LogicalKey::ArrowRight),
        KC_DOWN => Some(LogicalKey::ArrowDown),
        KC_ANSI_C => Some(LogicalKey::CopyColor),
        KC_ANSI_D => Some(LogicalKey::ToggleEyedropper),
        KC_ANSI_F => Some(LogicalKey::CycleColorFormat),
        KC_ANSI_U => Some(LogicalKey::ToggleRuler),
        KC_ANSI_COMMA => Some(LogicalKey::HistoryPrev),
        KC_ANSI_PERIOD => Some(LogicalKey::HistoryNext),
        // 文本编辑的退格/删除(非编辑态下引擎忽略)。
        KC_DELETE | KC_FORWARD_DELETE => Some(LogicalKey::Delete),
        // R5 注册表:工具快捷键(A/R/E/H/M/T/N/S/G/K/X)进入标注模式并选工具;
        // L/P/B 是合并工具的等效模式(直线/画笔/模糊)。C 保留为取色。
        KC_ANSI_A => Some(LogicalKey::Tool(AnnotationTool::Arrow)),
        KC_ANSI_R => Some(LogicalKey::Tool(AnnotationTool::Rect)),
        KC_ANSI_E => Some(LogicalKey::Tool(AnnotationTool::Ellipse)),
        KC_ANSI_H => Some(LogicalKey::Tool(AnnotationTool::Highlighter)),
        KC_ANSI_M => Some(LogicalKey::Tool(AnnotationTool::Mosaic)),
        KC_ANSI_T => Some(LogicalKey::Tool(AnnotationTool::Text)),
        KC_ANSI_N => Some(LogicalKey::Tool(AnnotationTool::Number)),
        KC_ANSI_S => Some(LogicalKey::Tool(AnnotationTool::Spotlight)),
        KC_ANSI_G => Some(LogicalKey::Tool(AnnotationTool::Magnifier)),
        KC_ANSI_K => Some(LogicalKey::Tool(AnnotationTool::Sticker)),
        KC_ANSI_X => Some(LogicalKey::Tool(AnnotationTool::Erase)),
        KC_ANSI_L => Some(LogicalKey::Mode(ToolMode::Line)),
        KC_ANSI_P => Some(LogicalKey::Mode(ToolMode::Pen)),
        KC_ANSI_B => Some(LogicalKey::Mode(ToolMode::Blur)),
        _ => None,
    }
}

/// 组合快捷键键码映射(Cmd/Ctrl 由调用方判定,Shift 决定重做)。
fn shortcut_key(code: u16, shift: bool) -> Option<LogicalKey> {
    match code {
        KC_ANSI_Z => Some(if shift {
            LogicalKey::Redo
        } else {
            LogicalKey::Undo
        }),
        KC_ANSI_Y => Some(LogicalKey::Redo),
        KC_ANSI_K => Some(LogicalKey::WindowPicker),
        KC_ANSI_C => Some(LogicalKey::CopyAction),
        KC_ANSI_S => Some(LogicalKey::SaveAction),
        KC_ANSI_V => Some(LogicalKey::PasteAction),
        _ => None,
    }
}

/// 非文本态及明确组合快捷键的直接映射分发（由 local monitor 调用）。
fn handle_shortcut_key(view: &SelectionView, event: &NSEvent) {
    let code = event.keyCode();
    let flags = event.modifierFlags();
    let shift = flags.contains(NSEventModifierFlags::Shift);
    let command =
        flags.intersects(NSEventModifierFlags::Command.union(NSEventModifierFlags::Control));
    let option = flags.contains(NSEventModifierFlags::Option);
    if command {
        if let Some(key) = shortcut_key(code, shift) {
            dispatch_input(view, InputEvent::Key { key, shift });
            return;
        }
    }
    if let Some(key) = map_key_code(code) {
        // Cmd/Ctrl/Option 组合不作为工具/模式/取色/格式/切模式快捷键(与 Windows/Linux 壳一致)。
        if (command || option)
            && matches!(
                key,
                LogicalKey::Tool(_)
                    | LogicalKey::Mode(_)
                    | LogicalKey::CopyColor
                    | LogicalKey::CycleColorFormat
                    | LogicalKey::ToggleRuler
                    | LogicalKey::ToggleEyedropper
                    | LogicalKey::HistoryPrev
                    | LogicalKey::HistoryNext
                    | LogicalKey::Space
            )
        {
            return;
        }
        dispatch_input(view, InputEvent::Key { key, shift });
    }
}

/// 标准 AppKit `SelectionView::keyDown:` 入口：文本输入态统一经
/// `interpretKeyEvents:` 交给系统 `NSTextInputContext` / IMK 管线，
/// 避免 `ctx.handleEvent` 与 `interpretKeyEvents:` 双重派发冲突。
fn handle_view_key_down(view: &SelectionView, event: &NSEvent) {
    let shift = event.modifierFlags().contains(NSEventModifierFlags::Shift);
    with_shell_state(|state| state.last_key_shift = shift);
    let accepts = STATE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|state| state.canvas.engine.accepts_text_input())
            .unwrap_or(false)
    });
    if !accepts {
        handle_shortcut_key(view, event);
        return;
    }
    ensure_overlay_key_and_responder(view, true);
    let events = NSArray::from_retained_slice(&[Retained::from(event)]);
    view.interpretKeyEvents(&events);
    if let Some(ctx) = view.inputContext() {
        ctx.invalidateCharacterCoordinates();
    }
}

// ---- R21/R8 文本输入:组合/提交到引擎的转发与输入上下文查询 ----

/// `NSRange` 的“无范围”值(NSNotFound, 0)。
fn not_found_range() -> NSRange {
    NSRange::new(NSNotFound as usize, 0)
}

/// 计算 `markedRange`：相对已提交文本末尾的 `(committed_utf16_len, marked_len)`。
fn compute_marked_range(committed_utf16_len: usize, marked: Option<&MarkedText>) -> NSRange {
    match marked {
        Some(marked) => NSRange::new(committed_utf16_len, marked.utf16_len()),
        None => not_found_range(),
    }
}

/// 计算 `selectedRange`：组合态相对已提交文本末尾偏移，非组合态位于已提交文本末尾。
fn compute_selected_range(committed_utf16_len: usize, marked: Option<&MarkedText>) -> NSRange {
    match marked {
        Some(marked) => NSRange::new(
            committed_utf16_len.saturating_add(marked.selected.location),
            marked.selected.length,
        ),
        None => NSRange::new(committed_utf16_len, 0),
    }
}

/// setMarkedText: 的入参校验:空串等于结束组合,选区钳制在组合串长度内。
fn marked_from_input(text: String, selected_range: NSRange) -> Option<MarkedText> {
    if text.is_empty() {
        return None;
    }
    let len = text.encode_utf16().count();
    let location = selected_range.location.min(len);
    let length = selected_range.length.min(len - location);
    Some(MarkedText {
        text,
        selected: NSRange::new(location, length),
    })
}

/// 读 shell 状态执行副作用;测试/收尾后状态缺失时静默忽略。
fn with_shell_state<R>(f: impl FnOnce(&mut ShellState) -> R) -> Option<R> {
    STATE.with(|slot| slot.borrow_mut().as_mut().map(f))
}

/// 当前活跃文本会话（文字标注或窗口速搜抽屉）的已提交文本副本。
fn committed_text_string() -> String {
    STATE.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|state| state.canvas.engine.committed_text())
            .map(ToOwned::to_owned)
            .unwrap_or_default()
    })
}

/// 按 UTF-16 `NSRange` 从已提交文本中提取子串（供 `attributedSubstringForProposedRange:`）。
fn utf16_substring_range(text: &str, range: NSRange) -> Option<(String, NSRange)> {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.is_empty() || range.location >= units.len() || range.length == 0 {
        return None;
    }
    let end = range.location.saturating_add(range.length).min(units.len());
    let actual = NSRange::new(range.location, end - range.location);
    let slice = String::from_utf16_lossy(&units[range.location..end]);
    Some((slice, actual))
}

/// 当前活跃文本会话（文字标注或窗口速搜抽屉）的已提交文本 UTF-16 长度;无会话为 0。
fn committed_utf16_len() -> usize {
    STATE.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|state| state.canvas.engine.committed_text())
            .map(|text| text.encode_utf16().count())
            .unwrap_or(0)
    })
}

fn state_marked() -> Option<MarkedText> {
    STATE.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|state| state.marked.clone())
    })
}

/// 提交文本(insertText:):结束组合态并交给引擎;无编辑会话时引擎自行忽略。
fn apply_committed_text(view: &SelectionView, text: String) {
    if text.is_empty() {
        return;
    }
    with_shell_state(|state| state.marked = None);
    dispatch_input(view, InputEvent::Text(text));
    if let Some(ctx) = view.inputContext() {
        ctx.invalidateCharacterCoordinates();
    }
}

/// 更新组合串(setMarkedText:):作为 preedit 交引擎绘制并刷新候选窗坐标。
fn apply_marked_text(view: &SelectionView, marked: Option<MarkedText>) {
    with_shell_state(|state| state.marked = marked.clone());
    let preedit = marked.map(|marked| marked.text).unwrap_or_default();
    dispatch_input(view, InputEvent::Composition(preedit));
    if let Some(ctx) = view.inputContext() {
        ctx.invalidateCharacterCoordinates();
    }
}

/// insertText:/setMarkedText: 的 string 参数可能是 NSString 或 NSAttributedString。
fn input_text(string: &AnyObject) -> String {
    if let Some(text) = string.downcast_ref::<NSString>() {
        return text.to_string();
    }
    if let Some(attributed) = string.downcast_ref::<NSAttributedString>() {
        return attributed.string().to_string();
    }
    String::new()
}

/// 文本光标在 AppKit 屏幕坐标系(主屏左下原点)的矩形:候选窗定位用（覆盖文字标注与窗口速搜抽屉）。
fn caret_screen_rect() -> Option<NSRect> {
    let (caret, text_size, frame_x, frame_y, frame_h, scale) = STATE.with(|slot| {
        let guard = slot.borrow();
        let state = guard.as_ref()?;
        let caret = state.canvas.engine.text_caret()?;
        let text_size = state.canvas.engine.active_text_line_height() as f64;
        Some((
            caret,
            text_size,
            state.frame_x,
            state.frame_y,
            state.frame_h,
            state.scale,
        ))
    })?;
    // 引擎物理像素(左上原点)→ AppKit 全局逻辑坐标(主屏左下原点)。
    let x = frame_x + f64::from(caret.0) / scale;
    let line_h = (text_size / scale).max(1.0);
    let y = frame_y + frame_h - f64::from(caret.1) / scale - line_h;
    Some(NSRect {
        origin: NSPoint { x, y },
        size: NSSize {
            width: 1.0,
            height: line_h,
        },
    })
}

/// 单次合成耗时(仅 Redraw 路径调用;ADR-007 护栏的可观察基线)。
fn compose_canvas(canvas: &mut Canvas) -> Option<Duration> {
    let started = Instant::now();
    let (w, h) = canvas.composer.size();
    let expected = w as usize * h as usize * 4;
    // 壳侧防御:compose_* 要求 out 长度与冻结帧严格一致,越界会 panic;
    // 长度不符时跳过本次合成而非崩溃。
    if canvas.scratch.len() == expected {
        let scene = canvas.engine.scene();
        let overlay = canvas.engine.annotation_overlay();
        if let Some(window_overlay) = canvas.engine.window_overlay() {
            let _ = canvas.composer.compose_into_dirty_window(
                &scene,
                &window_overlay,
                &mut canvas.scratch,
                canvas.last_scene.as_ref(),
            );
        } else {
            let _ = canvas.composer.compose_into_dirty(
                &scene,
                &overlay,
                &mut canvas.scratch,
                canvas.last_scene.as_ref(),
            );
        }
        canvas.last_scene = Some(scene);
        return Some(started.elapsed());
    }
    None
}

fn should_log_present(first: bool, last: Option<Instant>, now: Instant) -> bool {
    if first {
        return true;
    }
    last.map(|last| now.duration_since(last) >= Duration::from_millis(250))
        .unwrap_or(true)
}

/// RGBA→BGRA 通道交换,输出到呈现缓冲。
#[cfg(test)]
fn swizzle_rgba_to_bgra(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = 255;
    }
}

/// 仅在引擎要求 Redraw 时重合成;drawRect 直接绘制缓存 CGImage(ADR-007)。
fn present(state: &mut ShellState, view: &SelectionView) {
    let started = if state.timing {
        Some(Instant::now())
    } else {
        None
    };
    let compose_at = compose_canvas(&mut state.canvas);
    if compose_at.is_some() {
        rebuild_image(state);
        view.setNeedsDisplay(true);
        state.dirty = true;
    }
    if let Some(started) = started {
        let now = Instant::now();
        if should_log_present(
            state.last_present_log.is_none(),
            state.last_present_log,
            now,
        ) {
            eprintln!(
                "Cropmark overlay {}x{} present: compose={:?}, total={:?}",
                state.canvas.width,
                state.canvas.height,
                compose_at,
                started.elapsed()
            );
            state.last_present_log = Some(now);
        }
    }
}

/// 从 RGBA 合成缓冲构建 CGImage。provider 的 release 回调为空,数据由
/// `canvas.scratch` 保活:该缓冲定容(容量恒等于冻结帧),地址不漂移;
/// 旧 image 在缓冲被下一次 Redraw 覆写前即被替换丢弃。
fn rebuild_image(state: &mut ShellState) {
    let w = state.canvas.width as usize;
    let h = state.canvas.height as usize;
    let buffer = &state.canvas.scratch;
    let Some(provider) = (unsafe {
        CGDataProvider::with_data(
            std::ptr::null_mut(),
            buffer.as_ptr().cast::<c_void>(),
            buffer.len(),
            None,
        )
    }) else {
        return;
    };
    let Some(space) = CGColorSpace::new_device_rgb() else {
        return;
    };
    // 内存布局 R,G,B,A:Last + 32Big,免去每帧 RGBA→BGRA swizzle。
    let bitmap_info = CGBitmapInfo(CGImageAlphaInfo::Last.0 | CGImageByteOrderInfo::Order32Big.0);
    state.image = unsafe {
        CGImage::new(
            w,
            h,
            8,
            32,
            w * 4,
            Some(&space),
            bitmap_info,
            Some(&provider),
            std::ptr::null::<CGFloat>(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    };
}

/// drawRect:绘制缓存 CGImage(非翻转视图,CG 左下原点与视图一致,
/// 引擎帧第 0 行对应屏幕顶部,绘制结果正向)。
fn draw_cached_image(view: &SelectionView) {
    STATE.with(|slot| {
        let guard = slot.borrow();
        let Some(state) = guard.as_ref() else {
            return;
        };
        let Some(image) = state.image.as_ref() else {
            return;
        };
        let Some(context) = NSGraphicsContext::currentContext() else {
            return;
        };
        // graphicsPort 在 10.13 SDK 后被 Apple 标记 deprecated,但 objc2
        // 绑定未提供替代入口(drawRect 内取当前 CGContext 的既定通道)。
        #[allow(deprecated)]
        let port = context.graphicsPort();
        let cg_context = unsafe { &*(port.as_ptr() as *const CGContext) };
        CGContext::set_interpolation_quality(Some(cg_context), CGInterpolationQuality::None);
        let bounds = view.bounds();
        let rect = CGRect {
            origin: CGPoint {
                x: bounds.origin.x,
                y: bounds.origin.y,
            },
            size: CGSize {
                width: bounds.size.width,
                height: bounds.size.height,
            },
        };
        CGContext::draw_image(Some(cg_context), rect, Some(image));
    });
}

// 事件类型到壳内分发的兜底对照(供人工核对;NSEventType 常量即 AppKit 值)。
const _: () = {
    assert!(NSEventType::LeftMouseDown.0 == 1);
    assert!(NSEventType::LeftMouseUp.0 == 2);
    assert!(NSEventType::RightMouseDown.0 == 3);
    assert!(NSEventType::MouseMoved.0 == 5);
    assert!(NSEventType::LeftMouseDragged.0 == 6);
    assert!(NSEventType::KeyDown.0 == 10);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::buffer::{accept_buffer, RawBuffer};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
    use std::thread;
    use std::time::Duration;

    use crate::capture::snap::{
        SnapCapability, SnapContext, SnapHit, SnapKind, SnapProvider, SnapRect, SnapResult,
        SnapStack,
    };

    #[derive(Debug)]
    struct ScrollSnapProvider;

    static SCROLL_SNAP: ScrollSnapProvider = ScrollSnapProvider;

    impl SnapProvider for ScrollSnapProvider {
        fn capability(&self) -> SnapCapability {
            SnapCapability::Full
        }

        fn hit(&self, _context: SnapContext, _x: i32, _y: i32) -> SnapStack {
            SnapStack::new(vec![
                SnapHit {
                    kind: SnapKind::Control,
                    rect: SnapRect::new(20, 20, 40, 30),
                    label: None,
                },
                SnapHit {
                    kind: SnapKind::Window,
                    rect: SnapRect::new(10, 10, 200, 150),
                    label: None,
                },
            ])
        }
    }

    #[test]
    fn scroll_events_reach_the_local_input_monitor() {
        assert_ne!(INPUT_EVENT_MASK.0 & NSEventMask::ScrollWheel.0, 0);
    }

    #[test]
    fn precise_trackpad_scroll_switches_snap_levels() {
        let context = SnapContext::new((0, 0), (0, 0), 1.0);
        let mut engine = SelectionEngine::new(400, 300, FeatureFlags::default())
            .with_snap(&SCROLL_SNAP, context);
        let worker = SnapWorker::spawn(FrameSnap::new(&SCROLL_SNAP, context, engine.size()));
        engine.handle_event(InputEvent::PointerMove { x: 30, y: 30 });
        submit_engine_snap(&mut engine, Some(&worker));
        assert!(
            wait_for_snap(&mut engine, &worker),
            "timer-equivalent poll should apply the worker stack"
        );
        let control = engine.snap_highlight().unwrap();
        engine.handle_event(InputEvent::Wheel {
            delta: wheel_delta(0.1),
        });
        let window = engine.snap_highlight().unwrap();
        assert_eq!(
            window,
            PhysicalRect {
                x: 10,
                y: 10,
                width: 200,
                height: 150,
            }
        );
        assert_ne!(window, control);
        for delta in [0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            engine.handle_event(InputEvent::Wheel {
                delta: wheel_delta(delta),
            });
            assert_eq!(engine.snap_highlight(), Some(window));
        }
        engine.handle_event(InputEvent::Wheel {
            delta: wheel_delta(-0.1),
        });
        assert_eq!(engine.snap_highlight(), Some(control));
    }

    #[test]
    fn snap_submit_does_not_wait_for_a_stuck_hit_and_escape_still_cancels() {
        STUCK_HIT_ENTERED.store(false, Ordering::SeqCst);
        let context = SnapContext::new((0, 0), (0, 0), 1.0);
        let mut engine =
            SelectionEngine::new(200, 200, FeatureFlags::default()).with_snap(&STUCK_SNAP, context);
        let worker = SnapWorker::spawn(FrameSnap::new(&STUCK_SNAP, context, engine.size()));
        engine.handle_event(InputEvent::PointerMove { x: 12, y: 16 });
        let started = Instant::now();
        submit_engine_snap(&mut engine, Some(&worker));
        assert!(started.elapsed() < Duration::from_millis(200));
        let entered = Instant::now();
        while !STUCK_HIT_ENTERED.load(Ordering::SeqCst)
            && entered.elapsed() < Duration::from_secs(2)
        {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            STUCK_HIT_ENTERED.load(Ordering::SeqCst),
            "hit must run on the worker, not the caller"
        );
        engine.handle_event(InputEvent::LeftDown { x: 8, y: 8 });
        engine.handle_event(InputEvent::PointerMove { x: 48, y: 48 });
        engine.handle_event(InputEvent::LeftUp { x: 48, y: 48 });
        assert!(
            engine.selection().is_some(),
            "free drag must proceed while hit is stuck"
        );
        assert_eq!(
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::Escape,
                shift: false,
            }),
            EngineOutcome::Cancelled
        );
        drop(worker);
    }

    #[test]
    fn polled_result_for_a_previous_cursor_does_not_replace_highlight() {
        let context = SnapContext::new((0, 0), (0, 0), 1.0);
        let mut engine = SelectionEngine::new(400, 300, FeatureFlags::default())
            .with_snap(&SCROLL_SNAP, context);
        let worker = SnapWorker::spawn(FrameSnap::new(&SCROLL_SNAP, context, engine.size()));
        engine.handle_event(InputEvent::PointerMove { x: 30, y: 30 });
        submit_engine_snap(&mut engine, Some(&worker));
        assert!(wait_for_snap(&mut engine, &worker));
        let highlight = engine.snap_highlight();
        engine.handle_event(InputEvent::PointerMove { x: 35, y: 32 });
        assert!(!engine.apply_snap_result(SnapResult {
            generation: 1,
            cursor: (30, 30),
            stack: SnapStack::empty(),
        }));
        assert_eq!(engine.snap_highlight(), highlight);
        assert!(highlight.is_some());
    }

    #[test]
    fn shell_polls_snap_on_the_main_run_loop_and_stops_with_the_session() {
        let src = include_str!("macos.rs");
        let feed = fn_source(src, "fn feed_event(");
        assert!(feed.contains("submit_engine_snap"));
        let poll = fn_source(src, "fn poll_snap_results(");
        assert!(poll.contains("apply_engine_snap"));
        assert!(poll.contains("present"));
        let arm = fn_source(src, "fn arm_snap_worker(");
        assert!(arm.contains("prepare_session"));
        assert!(arm.contains("install_snap_timer"));
        assert!(arm.contains("submit_seeded_snap"));
        let finish = fn_source(src, "fn finish_shell(");
        assert!(finish.contains("stop_snap_timer"));
        assert!(finish.contains("end_session"));
        assert!(src.contains("CFRunLoopTimer::with_handler"));
    }

    #[test]
    fn seeded_snap_is_queued_only_after_the_first_present() {
        let src = include_str!("macos.rs");
        let start = src.find("fn start_shell(").expect("start_shell");
        let end = src.find("fn install_input_monitor(").expect("install");
        let body = &src[start..end];
        let seed = body.find("seed_engine_cursor(").expect("seed");
        let present = body.find("present(state, &view)").expect("present");
        let arm = body.find("arm_snap_worker(").expect("arm");
        assert!(
            seed < present && present < arm,
            "first frame is presented before the seeded snap request is queued"
        );
        let arm_fn = fn_source(src, "fn arm_snap_worker(");
        let spawn = arm_fn.find("SnapWorker::spawn").expect("spawn");
        let submit = arm_fn.find("submit_seeded_snap(").expect("submit");
        assert!(
            spawn < submit,
            "the worker must exist before the seeded pointer is queued"
        );
        assert!(!arm_fn.contains(".hit("));
        let seeded = fn_source(src, "fn submit_seeded_snap(");
        let valid = seeded.find("cursor_valid()").expect("valid");
        let moved = seeded.find("PointerMove").expect("move");
        let forward = seeded.find("submit_engine_snap").expect("submit");
        assert!(valid < moved && moved < forward);
    }

    #[test]
    fn seeded_cursor_submits_without_a_move_and_click_adopts_highlight() {
        DELAYED_HIT_COUNT.store(0, Ordering::SeqCst);
        let context = SnapContext::new((0, 0), (0, 0), 1.0);
        let mut engine = SelectionEngine::new(400, 300, FeatureFlags::default())
            .with_snap(&DELAYED_CONTROL_SNAP, context);
        let worker = SnapWorker::spawn(FrameSnap::new(
            &DELAYED_CONTROL_SNAP,
            context,
            engine.size(),
        ));

        seed_engine_cursor(&mut engine, None);
        let started = Instant::now();
        submit_seeded_snap(&mut engine, Some(&worker));
        assert!(started.elapsed() < Duration::from_millis(200));
        assert!(!engine.cursor_valid());
        assert!(engine.take_snap_request().is_none());
        assert_eq!(DELAYED_HIT_COUNT.load(Ordering::SeqCst), 0);

        seed_engine_cursor(&mut engine, Some((30, 30)));
        assert!(engine.cursor_valid());
        assert_eq!(engine.cursor(), (30, 30));
        assert!(
            engine.take_snap_request().is_none(),
            "seed only places the magnifier"
        );

        let started = Instant::now();
        submit_seeded_snap(&mut engine, Some(&worker));
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "submitting the seed waited for hit: {:?}",
            started.elapsed()
        );
        assert!(
            engine.snap_highlight().is_none(),
            "the caller must not apply the hit before returning"
        );
        assert!(engine.take_snap_request().is_none());

        assert!(
            wait_for_snap(&mut engine, &worker),
            "a valid seed must be queried without a later move message"
        );
        assert_eq!(DELAYED_HIT_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(
            (
                DELAYED_HIT_X.load(Ordering::SeqCst),
                DELAYED_HIT_Y.load(Ordering::SeqCst)
            ),
            (30, 30)
        );
        let expected = PhysicalRect {
            x: 20,
            y: 20,
            width: 40,
            height: 30,
        };
        assert_eq!(engine.snap_highlight(), Some(expected));
        engine.handle_event(InputEvent::LeftDown { x: 30, y: 30 });
        engine.handle_event(InputEvent::LeftUp { x: 30, y: 30 });
        assert_eq!(engine.selection(), Some(expected));
    }

    fn wait_for_snap(engine: &mut SelectionEngine, worker: &SnapWorker) -> bool {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            if apply_engine_snap(engine, Some(worker)) {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        apply_engine_snap(engine, Some(worker))
    }

    fn fn_source<'a>(src: &'a str, signature: &str) -> &'a str {
        let start = src.find(signature).expect(signature);
        let rest = &src[start..];
        let end = rest[signature.len()..]
            .find("\nfn ")
            .map(|index| signature.len() + index)
            .unwrap_or(rest.len());
        &rest[..end]
    }

    #[derive(Debug)]
    struct DelayedControlSnap;

    static DELAYED_CONTROL_SNAP: DelayedControlSnap = DelayedControlSnap;
    static DELAYED_HIT_COUNT: AtomicU32 = AtomicU32::new(0);
    static DELAYED_HIT_X: AtomicI32 = AtomicI32::new(0);
    static DELAYED_HIT_Y: AtomicI32 = AtomicI32::new(0);

    impl SnapProvider for DelayedControlSnap {
        fn capability(&self) -> SnapCapability {
            SnapCapability::Full
        }

        fn hit(&self, _context: SnapContext, x: i32, y: i32) -> SnapStack {
            DELAYED_HIT_COUNT.fetch_add(1, Ordering::SeqCst);
            DELAYED_HIT_X.store(x, Ordering::SeqCst);
            DELAYED_HIT_Y.store(y, Ordering::SeqCst);
            // 停在 worker 上。submit 若同步等待,上面的 200ms 断言会失败。
            thread::sleep(Duration::from_millis(300));
            SnapStack::new(vec![SnapHit {
                kind: SnapKind::Control,
                rect: SnapRect::new(20, 20, 40, 30),
                label: None,
            }])
        }
    }

    #[derive(Debug)]
    struct StuckSnap;

    static STUCK_SNAP: StuckSnap = StuckSnap;
    static STUCK_HIT_ENTERED: AtomicBool = AtomicBool::new(false);

    impl SnapProvider for StuckSnap {
        fn capability(&self) -> SnapCapability {
            SnapCapability::Full
        }

        fn hit(&self, _context: SnapContext, _x: i32, _y: i32) -> SnapStack {
            STUCK_HIT_ENTERED.store(true, Ordering::SeqCst);
            // 停在 worker 上一段时间。submit 若同步等待,测试会超过 200ms。
            thread::sleep(Duration::from_millis(300));
            SnapStack::empty()
        }
    }

    #[test]
    fn key_codes_map_to_engine_logical_keys() {
        assert_eq!(map_key_code(KC_RETURN), Some(LogicalKey::Enter));
        assert_eq!(map_key_code(KC_ESCAPE), Some(LogicalKey::Escape));
        assert_eq!(map_key_code(KC_TAB), Some(LogicalKey::Tab));
        assert_eq!(map_key_code(KC_SPACE), Some(LogicalKey::Space));
        assert_eq!(map_key_code(KC_LEFT), Some(LogicalKey::ArrowLeft));
        assert_eq!(map_key_code(KC_UP), Some(LogicalKey::ArrowUp));
        assert_eq!(map_key_code(KC_RIGHT), Some(LogicalKey::ArrowRight));
        assert_eq!(map_key_code(KC_DOWN), Some(LogicalKey::ArrowDown));
        assert_eq!(map_key_code(KC_ANSI_C), Some(LogicalKey::CopyColor));
        assert_eq!(map_key_code(KC_ANSI_F), Some(LogicalKey::CycleColorFormat));
        assert_eq!(map_key_code(KC_HOME), Some(LogicalKey::Home));
        assert_eq!(map_key_code(KC_END), Some(LogicalKey::End));
        // 文本编辑的退格/删除(与 Windows 壳同义)。
        assert_eq!(map_key_code(KC_DELETE), Some(LogicalKey::Delete));
        assert_eq!(map_key_code(KC_FORWARD_DELETE), Some(LogicalKey::Delete));
        assert_eq!(map_key_code(0x0A), None);
    }

    #[test]
    fn shortcut_keys_cover_undo_redo_and_window_actions() {
        assert_eq!(shortcut_key(KC_ANSI_Z, false), Some(LogicalKey::Undo));
        assert_eq!(shortcut_key(KC_ANSI_Z, true), Some(LogicalKey::Redo));
        assert_eq!(shortcut_key(KC_ANSI_Y, false), Some(LogicalKey::Redo));
        assert_eq!(shortcut_key(KC_ANSI_Y, true), Some(LogicalKey::Redo));
        assert_eq!(shortcut_key(KC_ANSI_K, false), Some(LogicalKey::WindowPicker));
        assert_eq!(shortcut_key(KC_ANSI_C, false), Some(LogicalKey::CopyAction));
        assert_eq!(shortcut_key(KC_ANSI_S, false), Some(LogicalKey::SaveAction));
        assert_eq!(shortcut_key(KC_ANSI_V, false), Some(LogicalKey::PasteAction));
        assert_eq!(shortcut_key(KC_ANSI_A, false), None);
    }

    #[test]
    fn ime_range_offsets_window_level_and_monitor_passthrough_follow_r8() {
        // R8: 非文本输入态保持屏保级，文本输入态降级至 floating 层级，确保系统与第三方 IME 候选栏可见。
        assert_eq!(overlay_window_level(false), kCGScreenSaverWindowLevel as isize);
        assert_eq!(overlay_window_level(true), kCGFloatingWindowLevel as isize);
        assert!(overlay_window_level(true) < kCGScreenSaverWindowLevel as isize);
        assert!(event_targets_overlay(100, Some(100)));
        assert!(event_targets_overlay(0, Some(100)));
        assert!(!event_targets_overlay(202, Some(100)));
        assert_eq!(
            utf16_substring_range("你好世界", NSRange::new(1, 2)),
            Some(("好世".to_owned(), NSRange::new(1, 2)))
        );
        assert_eq!(utf16_substring_range("你好", NSRange::new(5, 1)), None);

        // R8: 本地事件监听在文本输入态放行非组合快捷键的 KeyDown 交 IMK，
        // 同时仍拦截 Cmd/Ctrl+K/C/S/Z/Y 避免双分发。
        assert!(!should_monitor_passthrough_key(false, KC_ANSI_A, false, false));
        assert!(!should_monitor_passthrough_key(false, KC_SPACE, false, false));
        assert!(should_monitor_passthrough_key(true, KC_ANSI_A, false, false));
        assert!(should_monitor_passthrough_key(true, KC_SPACE, false, false));
        assert!(should_monitor_passthrough_key(true, KC_SPACE, false, true));
        assert!(!should_monitor_passthrough_key(true, KC_ANSI_K, false, true));
        assert!(!should_monitor_passthrough_key(true, KC_ANSI_C, false, true));
        assert!(!should_monitor_passthrough_key(true, KC_ANSI_S, false, true));
        assert!(!should_monitor_passthrough_key(true, KC_ANSI_Z, false, true));

        // R8: markedRange / selectedRange 相对已提交文本 UTF-16 长度偏移。
        let committed_len = "你好".encode_utf16().count();
        assert_eq!(committed_len, 2);
        assert_eq!(compute_marked_range(committed_len, None), not_found_range());
        assert_eq!(
            compute_selected_range(committed_len, None),
            NSRange::new(2, 0)
        );
        let marked = marked_from_input("shijie".into(), NSRange::new(3, 2)).unwrap();
        assert_eq!(
            compute_marked_range(committed_len, Some(&marked)),
            NSRange::new(2, 6)
        );
        assert_eq!(
            compute_selected_range(committed_len, Some(&marked)),
            NSRange::new(5, 2)
        );

        // R8: create_key_window 不再使用非激活面板掩码。
        let src = include_str!("macos.rs");
        let create_fn = fn_source(src, "unsafe fn create_key_window(");
        assert!(
            !create_fn.contains("NSWindowStyleMask::NonactivatingPanel"),
            "create_key_window must not use NonactivatingPanel"
        );

        // 懒加载会话代际校验：旧会话回调不覆盖新会话。
        assert!(lazy_windows_session_matches(42, 42));
        assert!(!lazy_windows_session_matches(43, 42));
    }

    #[test]
    fn marked_from_input_clears_empty_and_clamps_selection() {
        assert_eq!(marked_from_input(String::new(), NSRange::new(0, 0)), None);
        // 中文 1 个 UTF-16 码元;越界选区钳回长度内。
        let marked = marked_from_input("中".into(), NSRange::new(5, 9)).unwrap();
        assert_eq!(marked.utf16_len(), 1);
        assert_eq!(marked.selected, NSRange::new(1, 0));
        // 组合串内部的合法选区原样保留。
        let marked = marked_from_input("ni".into(), NSRange::new(1, 1)).unwrap();
        assert_eq!(marked.selected, NSRange::new(1, 1));
    }

    #[test]
    fn not_found_range_matches_foundation_convention() {
        let range = not_found_range();
        assert_eq!(range.length, 0);
        assert_eq!(range.location, NSNotFound as usize);
    }

    #[test]
    fn quiet_actions_map_and_exclude_annotate_cancel_color() {
        assert_eq!(
            quiet_action_for(SelectionAction::Copy),
            Some(QuietAction::Copy)
        );
        assert_eq!(
            quiet_action_for(SelectionAction::Save),
            Some(QuietAction::Save)
        );
        assert_eq!(
            quiet_action_for(SelectionAction::QuickSave),
            Some(QuietAction::QuickSave)
        );
        assert_eq!(
            quiet_action_for(SelectionAction::Pin),
            Some(QuietAction::Pin)
        );
        // R2:取字不再是静默动作,它提交区域并打开工作区覆盖层。
        assert_eq!(quiet_action_for(SelectionAction::Ocr), None);
        // R4:二维码识别同样提交区域,走工作区面板而不是静默动作。
        assert_eq!(quiet_action_for(SelectionAction::Qr), None);
        // R3:录屏由会话层启动,不走静默完成。
        assert_eq!(quiet_action_for(SelectionAction::Recording), None);
        assert_eq!(quiet_action_for(SelectionAction::Annotate), None);
        assert_eq!(quiet_action_for(SelectionAction::Cancel), None);
        assert_eq!(quiet_action_for(SelectionAction::CopyColor), None);
    }

    #[test]
    fn ocr_outcome_needs_a_selection_and_keeps_rect() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default());
        assert_eq!(ocr_outcome(&engine), None);
        engine.handle_event(InputEvent::LeftDown { x: 5, y: 6 });
        engine.handle_event(InputEvent::PointerMove { x: 35, y: 46 });
        engine.handle_event(InputEvent::LeftUp { x: 35, y: 46 });
        let rect = engine.selection().unwrap();
        assert_eq!(
            ocr_outcome(&engine),
            Some(RegionOutcome::Ocr(rect, Vec::new()))
        );
    }

    #[test]
    fn qr_outcome_needs_a_selection_and_keeps_rect() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default());
        assert_eq!(qr_outcome(&engine), None);
        engine.handle_event(InputEvent::LeftDown { x: 5, y: 6 });
        engine.handle_event(InputEvent::PointerMove { x: 35, y: 46 });
        engine.handle_event(InputEvent::LeftUp { x: 35, y: 46 });
        let rect = engine.selection().unwrap();
        assert_eq!(
            qr_outcome(&engine),
            Some(RegionOutcome::Qr(rect, Vec::new()))
        );
    }

    #[test]
    fn recording_outcome_needs_a_selection_and_keeps_rect() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default());
        assert_eq!(recording_outcome(&engine), None);
        engine.handle_event(InputEvent::LeftDown { x: 5, y: 6 });
        engine.handle_event(InputEvent::PointerMove { x: 35, y: 46 });
        engine.handle_event(InputEvent::LeftUp { x: 35, y: 46 });
        let rect = engine.selection().unwrap();
        assert_eq!(
            recording_outcome(&engine),
            Some(RegionOutcome::Recording(rect, Vec::new()))
        );
    }

    #[test]
    fn annotate_outcome_needs_a_selection_and_keeps_rect() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default());
        assert_eq!(annotate_outcome(&engine), None);
        engine.handle_event(InputEvent::LeftDown { x: 5, y: 6 });
        engine.handle_event(InputEvent::PointerMove { x: 35, y: 46 });
        engine.handle_event(InputEvent::LeftUp { x: 35, y: 46 });
        let rect = engine.selection().unwrap();
        assert_eq!(
            annotate_outcome(&engine),
            Some(RegionOutcome::Annotate(rect, Vec::new()))
        );
    }

    #[test]
    fn swizzle_swaps_rgb_channels_only() {
        let src = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut dst = vec![0u8; 8];
        swizzle_rgba_to_bgra(&src, &mut dst);
        assert_eq!(dst, vec![3, 2, 1, 255, 7, 6, 5, 255]);
        // 长度不齐时,剩余尾部不参与交换。
        let src = [1, 2, 3, 4, 9];
        let mut dst = vec![0u8; 5];
        swizzle_rgba_to_bgra(&src, &mut dst);
        assert_eq!(dst, vec![3, 2, 1, 255, 0]);
    }

    #[test]
    fn color_text_is_hex_plus_rgb() {
        let pixel = [0x2D, 0xD4, 0xBF, 255];
        let text = format!(
            "{} {}",
            composer::hex_readout(pixel),
            composer::rgb_readout(pixel)
        );
        assert_eq!(text, "#2DD4BF R 45 G 212 B 191");
    }

    #[test]
    fn compose_skips_on_mismatched_buffer_lengths() {
        let frame = accept_buffer(RawBuffer::ready(4, 4, vec![9u8; 64])).unwrap();
        let composer = Composer::new(&frame).unwrap();
        let mut canvas = Canvas {
            engine: SelectionEngine::new(4, 4, FeatureFlags::default()),
            composer,
            scratch: vec![0; 8], // 故意错误长度:防御路径返回 None 且不 panic。
            present_buf: Vec::new(),
            width: 4,
            height: 4,
            last_scene: None,
        };
        assert!(compose_canvas(&mut canvas).is_none());
    }

    #[test]
    fn present_log_throttles_after_first_frame() {
        let t0 = Instant::now();
        assert!(should_log_present(true, None, t0));
        assert!(!should_log_present(
            false,
            Some(t0),
            t0 + Duration::from_millis(100)
        ));
        assert!(should_log_present(
            false,
            Some(t0),
            t0 + Duration::from_millis(250)
        ));
    }

    #[test]
    fn shell_does_not_call_nested_next_event_pump() {
        // 嵌套 nextEventMatchingMask 在 macOS 27 会把主线程打满。选区必须走
        // NSEvent 本地监听 + NSApp 自己的事件循环。
        let src = include_str!("macos.rs");
        let forbidden = concat!("nextEventMatchingMask", "_untilDate_inMode_dequeue");
        assert!(
            !src.contains(forbidden),
            "do not nest nextEventMatchingMask in the macOS selection shell"
        );
    }

    #[test]
    fn appkit_mouse_location_flips_y_so_bottom_is_not_engine_top() {
        // 与 geometry 回归同构:漏翻转时底部点击会变成引擎 y=0,选区钉在顶边.
        let (x, y) = geometry::appkit_global_to_physical(40.0, 0.0, 0.0, 0.0, 600.0, 2.0);
        assert_eq!((x, y), (80, 1200));
        let (x, y) = geometry::appkit_global_to_physical(40.0, 600.0, 0.0, 0.0, 600.0, 2.0);
        assert_eq!((x, y), (80, 0));
        let (x, y) = geometry::backing_to_engine(80.0, 0.0, 1200.0, 1200.0, 1200.0, 1200.0);
        assert_eq!((x, y), (80, 1200));
    }

    #[test]
    fn first_present_seeds_cursor_from_mouse_location() {
        let src = include_str!("macos.rs");
        let start = src.find("fn start_shell(").expect("start_shell");
        let body = &src[start..];
        let seed = body
            .find("seed_engine_cursor(")
            .expect("seed before present");
        let present = body.find("present(state, &view)").expect("first present");
        assert!(
            seed < present,
            "cursor must be seeded before the first present"
        );
    }

    #[test]
    fn backing_seed_uses_engine_ratio_not_monitor_scale() {
        // 800×600 点、视图 backing 1.25(1000×750)、抓屏仍是 1x(800×600)。
        // 硬乘 1.25 会得到约 (250, 563);应按比例落在 (200, 450)。
        let point = map_mouse_location_to_engine(
            200.0, 150.0, 0.0, 0.0, 800.0, 600.0, 1000.0, 750.0, 800.0, 600.0,
        )
        .expect("pointer inside frame");
        assert_eq!(point, (200, 450));
        assert_eq!(
            point,
            geometry::backing_to_engine(250.0, 187.5, 1000.0, 750.0, 800.0, 600.0)
        );
        // 2x backing、1x 引擎:局部 (100, 856) 不得变成 (200, 200)。
        assert_eq!(
            map_mouse_location_to_engine(
                100.0, 856.0, 0.0, 0.0, 1470.0, 956.0, 2940.0, 1912.0, 1470.0, 956.0,
            ),
            Some((100, 100))
        );
        // backing 尺寸会在比例里约掉:1x/1.25/2x 视图落到同一引擎像素。
        let at_scale = |backing_w: f64, backing_h: f64| {
            map_mouse_location_to_engine(
                200.0, 150.0, 0.0, 0.0, 800.0, 600.0, backing_w, backing_h, 800.0, 600.0,
            )
        };
        assert_eq!(at_scale(800.0, 600.0), Some((200, 450)));
        assert_eq!(at_scale(1000.0, 750.0), Some((200, 450)));
        assert_eq!(at_scale(1600.0, 1200.0), Some((200, 450)));
    }

    #[test]
    fn pointer_outside_frame_or_unreadable_does_not_seed() {
        assert!(map_mouse_location_to_engine(
            -0.1, 10.0, 0.0, 0.0, 1920.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
        )
        .is_none());
        // 贴在右/上边界仍属于本帧;越过边界才不 seed。
        assert_eq!(
            map_mouse_location_to_engine(
                1920.0, 10.0, 0.0, 0.0, 1920.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
            ),
            Some((1920, 1070))
        );
        assert_eq!(
            map_mouse_location_to_engine(
                10.0, 1080.0, 0.0, 0.0, 1920.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
            ),
            Some((10, 0))
        );
        assert!(map_mouse_location_to_engine(
            1920.5, 10.0, 0.0, 0.0, 1920.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
        )
        .is_none());
        assert!(map_mouse_location_to_engine(
            10.0, 1080.5, 0.0, 0.0, 1920.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
        )
        .is_none());
        assert!(map_mouse_location_to_engine(
            10.0, -0.1, 0.0, 0.0, 1920.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
        )
        .is_none());
        assert!(map_mouse_location_to_engine(
            f64::NAN,
            10.0,
            0.0,
            0.0,
            1920.0,
            1080.0,
            1920.0,
            1080.0,
            1920.0,
            1080.0,
        )
        .is_none());
        assert!(map_mouse_location_to_engine(
            10.0,
            f64::INFINITY,
            0.0,
            0.0,
            1920.0,
            1080.0,
            1920.0,
            1080.0,
            1920.0,
            1080.0,
        )
        .is_none());
        assert!(map_mouse_location_to_engine(
            10.0, 10.0, 0.0, 0.0, 0.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
        )
        .is_none());
        assert!(map_mouse_location_to_engine(
            10.0, 10.0, 0.0, 0.0, 1920.0, 1080.0, 0.0, 1080.0, 1920.0, 1080.0,
        )
        .is_none());

        let mut engine = SelectionEngine::new(1920, 1080, FeatureFlags::default());
        seed_engine_cursor(
            &mut engine,
            map_mouse_location_to_engine(
                -0.1, 10.0, 0.0, 0.0, 1920.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
            ),
        );
        assert!(!engine.cursor_valid());
        assert_eq!(engine.cursor(), (0, 0));
        assert!(!engine.scene().cursor_valid);
    }

    #[test]
    fn secondary_and_negative_frames_seed_only_inside() {
        // 右侧副屏:距左 100、距底 80 → 引擎 y 靠近顶边,不是 (0,0)。
        assert_eq!(
            map_mouse_location_to_engine(
                1540.0, 80.0, 1440.0, 0.0, 1920.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
            ),
            Some((100, 1000))
        );
        // 主屏上的指针不属于这块 frame。
        assert!(map_mouse_location_to_engine(
            100.0, 100.0, 1440.0, 0.0, 1920.0, 1080.0, 1920.0, 1080.0, 1920.0, 1080.0,
        )
        .is_none());
        // 左侧负坐标屏。
        assert_eq!(
            map_mouse_location_to_engine(
                -1900.0, 100.0, -2000.0, 0.0, 2000.0, 1000.0, 2000.0, 1000.0, 2000.0, 1000.0,
            ),
            Some((100, 900))
        );
    }

    #[test]
    fn bottom_edge_seed_is_not_the_engine_origin() {
        let point = map_mouse_location_to_engine(
            40.0, 0.0, 0.0, 0.0, 600.0, 600.0, 600.0, 600.0, 600.0, 600.0,
        )
        .expect("bottom edge is inside the frame");
        assert_eq!(point, (40, 600));
        let mut engine = SelectionEngine::new(600, 600, FeatureFlags::default());
        seed_engine_cursor(&mut engine, Some(point));
        assert!(engine.cursor_valid());
        assert_eq!(engine.cursor(), (40, 599));
        assert_ne!(engine.cursor(), (0, 0));
        assert!(engine.scene().cursor_valid);
    }

    #[test]
    fn seeded_click_without_move_keeps_the_point_for_every_shell_mode() {
        let point = map_mouse_location_to_engine(
            200.0, 150.0, 0.0, 0.0, 800.0, 600.0, 1000.0, 750.0, 800.0, 600.0,
        )
        .expect("interior point");
        let modes = [
            FeatureFlags::default(),
            FeatureFlags {
                long_capture: true,
                ..FeatureFlags::default()
            },
            FeatureFlags {
                recording: true,
                recording_entry: true,
                record_fps: 30,
                ..FeatureFlags::default()
            },
        ];
        for flags in modes {
            let mut engine = SelectionEngine::new(800, 600, flags);
            seed_engine_cursor(&mut engine, Some(point));
            assert_eq!(engine.cursor(), point);
            assert!(engine.scene().cursor_valid);
            engine.handle_event(InputEvent::LeftDown {
                x: point.0,
                y: point.1,
            });
            engine.handle_event(InputEvent::LeftUp {
                x: point.0,
                y: point.1,
            });
            assert_eq!(engine.cursor(), point);
            assert!(engine.cursor_valid());
            assert!(
                engine.selection().is_none(),
                "no snap highlight, a click without movement does not invent a selection"
            );
        }
    }

    #[test]
    fn cursor_kind_refines_move_and_maps_every_hint() {
        let selected = EngineState::Selected;
        let moving = EngineState::Moving {
            origin: PhysicalRect {
                x: 10,
                y: 10,
                width: 40,
                height: 30,
            },
            grab_x: 20,
            grab_y: 20,
        };
        assert_eq!(
            cursor_kind(CursorHint::Crosshair, &selected),
            CursorKind::Crosshair
        );
        assert_eq!(
            cursor_kind(CursorHint::Move, &selected),
            CursorKind::OpenHand
        );
        assert_eq!(
            cursor_kind(CursorHint::Move, &moving),
            CursorKind::ClosedHand
        );
        assert_eq!(
            cursor_kind(CursorHint::Pointer, &selected),
            CursorKind::Arrow
        );
        assert_eq!(cursor_kind(CursorHint::Arrow, &selected), CursorKind::Arrow);
        assert_eq!(
            cursor_kind(CursorHint::ResizeNS, &selected),
            CursorKind::ResizeNS
        );
        assert_eq!(
            cursor_kind(CursorHint::ResizeEW, &selected),
            CursorKind::ResizeEW
        );
        assert_eq!(
            cursor_kind(CursorHint::ResizeNWSE, &selected),
            CursorKind::ResizeNWSE
        );
        assert_eq!(
            cursor_kind(CursorHint::ResizeNESW, &selected),
            CursorKind::ResizeNESW
        );
    }

    #[test]
    fn resize_symbols_cover_four_directions_and_nothing_else() {
        let mut names: Vec<&str> = [
            CursorKind::ResizeNS,
            CursorKind::ResizeEW,
            CursorKind::ResizeNWSE,
            CursorKind::ResizeNESW,
        ]
        .into_iter()
        .map(|kind| resize_symbol(kind).expect("resize 提示都应有符号"))
        .collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
        // 非 resize 形态不自绘。
        assert_eq!(resize_symbol(CursorKind::Crosshair), None);
        assert_eq!(resize_symbol(CursorKind::OpenHand), None);
        assert_eq!(resize_symbol(CursorKind::ClosedHand), None);
        assert_eq!(resize_symbol(CursorKind::Arrow), None);
    }

    fn assert_dual_color_crosshair(sprite: CrosshairSprite) {
        let (cx, cy) = sprite.hotspot();
        let half = sprite.thickness / 2;
        assert_eq!(sprite.size % 2, 1);
        assert_eq!((cx, cy), (sprite.size / 2, sprite.size / 2));
        assert!(sprite.thickness >= 3 && sprite.thickness % 2 == 1);
        // 中心热点像素镂空:热点仍对准指针像素,但该像素透明。
        assert_eq!(sprite.pixel(cx, cy), CrosshairPixel::Empty);
        assert_eq!(sprite.pixel(cx + 1, cy), CrosshairPixel::Core);
        assert_eq!(sprite.pixel(cx, cy + 1), CrosshairPixel::Core);
        assert_eq!(sprite.pixel(cx + half + 1, cy + half), CrosshairPixel::Core);
        assert_eq!(
            sprite.pixel(cx + half + 1, cy + half + 1),
            CrosshairPixel::Outline
        );
        assert_eq!(
            sprite.pixel(cx, cy.saturating_sub(sprite.arm + 1)),
            CrosshairPixel::Outline
        );
        assert_eq!(sprite.pixel(0, 0), CrosshairPixel::Empty);
        let rgba = sprite.rgba();
        let core = (cy * sprite.size + cx + 1) * 4;
        assert_eq!(&rgba[core..core + 4], &[0xf7, 0xf7, 0xf7, 0xff]);
        let outline = ((cy + half + 1) * sprite.size + cx + half + 1) * 4;
        assert_eq!(&rgba[outline..outline + 4], &[0x14, 0x14, 0x14, 0xff]);
    }

    #[test]
    fn dual_color_crosshair_has_light_core_and_dark_outline() {
        assert_dual_color_crosshair(CrosshairSprite::for_scale(1.0));
        assert_dual_color_crosshair(CrosshairSprite::fallback());
    }

    #[test]
    fn crosshair_sprite_scales_arm_with_frame_scale() {
        let base = CrosshairSprite::for_scale(1.0);
        assert_eq!(base.arm, CrosshairSprite::BASE_ARM);
        assert_eq!(base.thickness, 3);
        // 200% 时臂长翻倍;线芯 3*2=6,抬到奇数 7,边长仍为奇数。
        let scaled = CrosshairSprite::for_scale(2.0);
        assert_eq!(scaled.arm, base.arm * 2);
        assert_eq!(scaled.thickness, 7);
        assert_eq!(scaled.size % 2, 1);
        assert_dual_color_crosshair(scaled);
    }

    #[test]
    fn appkit_cursor_queries_reapply_the_current_kind() {
        let src = include_str!("macos.rs");
        assert!(
            src.contains("method(cursorUpdate:)"),
            "AppKit cursorUpdate must reapply the current cursor"
        );
        assert!(
            src.contains("method(resetCursorRects)"),
            "cursor rects must publish the current cursor"
        );
        assert!(
            !src.contains("if state.applied_cursor == Some(kind) {\n        return;"),
            "unchanged cursor kind must still be set"
        );
    }

    #[test]
    fn crosshair_hint_does_not_use_system_crosshair_cursor() {
        let src = include_str!("macos.rs");
        let forbidden = concat!("NSCursor::", "crosshairCursor()");
        assert!(
            !src.contains(forbidden),
            "Crosshair must use the dual-color sprite, not system crosshairCursor"
        );
    }

    #[test]
    fn engine_cursor_hints_map_to_shell_kinds_across_interactions() {
        // 关闭放大镜:只核对选区几何→光标形态的整链路(避开面板命中)。
        let flags = FeatureFlags {
            magnifier: false,
            ..FeatureFlags::default()
        };
        let mut engine = SelectionEngine::new(320, 200, flags);
        let kind = |engine: &SelectionEngine, x: i32, y: i32| {
            cursor_kind(engine.cursor_for(x, y), engine.state())
        };
        // 空白 → 十字。
        assert_eq!(kind(&engine, 10, 10), CursorKind::Crosshair);
        // 拖出选区:内部 → 开手,角/边 → resize,空白 → 十字。
        engine.handle_event(InputEvent::LeftDown { x: 40, y: 30 });
        engine.handle_event(InputEvent::PointerMove { x: 200, y: 120 });
        engine.handle_event(InputEvent::LeftUp { x: 200, y: 120 });
        assert_eq!(kind(&engine, 120, 75), CursorKind::OpenHand);
        assert_eq!(kind(&engine, 40, 30), CursorKind::ResizeNWSE);
        assert_eq!(kind(&engine, 120, 30), CursorKind::ResizeNS);
        assert_eq!(kind(&engine, 10, 10), CursorKind::Crosshair);
        // 按下选区内部拖移 → 闭合手;松开后回到开手。
        engine.handle_event(InputEvent::LeftDown { x: 120, y: 75 });
        assert_eq!(kind(&engine, 120, 75), CursorKind::ClosedHand);
        engine.handle_event(InputEvent::LeftUp { x: 120, y: 75 });
        assert_eq!(kind(&engine, 120, 75), CursorKind::OpenHand);
    }

    #[test]
    fn should_cancel_covers_epoch_and_abandoned_without_overriding_outcome() {
        // 无终态且基线未变、未放弃 → 不取消。
        assert!(!should_cancel(false, false, 7, 7));
        // 关闭代际变化(stale 重置/超时兜底)→ 取消。
        assert!(should_cancel(false, false, 7, 8));
        // 派发方放弃(主线程进入超时)→ 取消。
        assert!(should_cancel(false, true, 7, 7));
        assert!(should_cancel(false, true, 7, 8));
        // 已有终态:任何新信号都不覆盖。
        assert!(!should_cancel(true, false, 7, 7));
        assert!(!should_cancel(true, false, 7, 8));
        assert!(!should_cancel(true, true, 7, 7));
    }

    #[test]
    fn timeout_and_panic_errors_are_localized_retryable_messages() {
        let timeout = CaptureError::timeout(
            "error.capture.shell_entry_timeout",
            "error.capture.timeout_hint",
        );
        assert_eq!(
            timeout.kind,
            crate::capture::error::CaptureErrorKind::Timeout
        );
        assert!(!timeout.message.contains("error.capture"));
        assert!(timeout.hint.is_some());

        let panic = CaptureError::api("error.capture.shell_panic");
        assert!(!panic.message.contains("error.capture"));
        assert!(!panic.user_message().is_empty());
    }
}
