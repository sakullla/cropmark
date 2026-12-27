//! R7:元素级吸附抽象。命中栈自最深控件到顶层窗口,平台实现见
//! `windows` / `macos` / `linux` 子模块(平台任务填充;本任务只注册降级
//! provider 并接通壳与覆盖层)。
//!
//! 坐标契约:provider 收到 `SnapContext`(显示器物理/逻辑原点与缩放)与
//! **帧像素**查询点,返回矩形用**屏幕物理像素**;壳侧 `FrameSnap` 统一
//! 平移到帧坐标并裁进帧内,引擎只消费帧坐标。

// 命中栈与能力枚举是 snap-windows/snap-macos/snap-linux 的公共落点;核心
// 任务只走到降级分支,先整体豁免 dead_code,平台实现接入后移除。
#![allow(dead_code)]

use std::fmt::Debug;

use super::geometry::PhysicalRect;

/// 命中项层级:控件(更深)或窗口(顶层)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapKind {
    Control,
    Window,
}

/// 屏幕坐标矩形(物理像素,原点可为负:副屏可位于主屏左侧/上方)。
/// 平移到帧坐标后由 `clamped_to_frame` 转为非负的 `PhysicalRect`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl SnapRect {
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn right(self) -> i64 {
        i64::from(self.x) + i64::from(self.width)
    }

    fn bottom(self) -> i64 {
        i64::from(self.y) + i64::from(self.height)
    }
}

/// 命中栈中的一项(矩形为屏幕物理像素,可为负)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapHit {
    pub kind: SnapKind,
    pub rect: SnapRect,
    /// 可读名称(窗口标题/控件名);缺失时为 None。
    pub label: Option<String>,
}

/// 平台查询上下文:显示器几何与缩放,平台 provider 用它把帧像素坐标
/// 换算到系统坐标系(macOS 的 CGWindowList/AX 用逻辑点;Windows/X11 用物理像素)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapContext {
    /// 显示器物理原点(帧左上角的屏幕物理像素坐标,可为负)。
    pub origin: (i32, i32),
    /// 显示器逻辑原点(系统点坐标系;与 `scale` 一起还原物理坐标)。
    pub logical_origin: (i32, i32),
    /// 帧 DPI 缩放(逻辑 → 物理)。
    pub scale: f64,
}

impl SnapContext {
    pub fn new(origin: (i32, i32), logical_origin: (i32, i32), scale: f64) -> Self {
        Self {
            origin,
            logical_origin,
            scale: if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            },
        }
    }

    /// 帧像素点 → 屏幕物理像素。
    pub fn to_screen(self, x: i32, y: i32) -> (i32, i32) {
        (
            x.saturating_add(self.origin.0),
            y.saturating_add(self.origin.1),
        )
    }

    /// 帧像素点 → 显示器逻辑点(系统点坐标)。
    pub fn to_logical(self, x: i32, y: i32) -> (i32, i32) {
        (
            self.logical_origin.0 + (f64::from(x) / self.scale).round() as i32,
            self.logical_origin.1 + (f64::from(y) / self.scale).round() as i32,
        )
    }
}

/// 层级切换方向:父子层级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapStep {
    /// 父级方向:向顶层窗口移动(命中栈索引 +1)。
    Parent,
    /// 子级方向:向更深的控件移动(命中栈索引 -1)。
    Child,
}

/// 命中栈:自最深控件到顶层窗口。同一坐标重叠的窗口/嵌套控件都进栈。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapStack {
    hits: Vec<SnapHit>,
}

impl SnapStack {
    pub fn new(hits: Vec<SnapHit>) -> Self {
        Self { hits }
    }

    pub fn empty() -> Self {
        Self::default()
    }

    pub fn hits(&self) -> &[SnapHit] {
        &self.hits
    }

    pub fn len(&self) -> usize {
        self.hits.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&SnapHit> {
        self.hits.get(index)
    }

    /// 默认高亮层级:最深控件(栈首)。空栈返回 None。
    pub fn default_index(&self) -> Option<usize> {
        if self.hits.is_empty() {
            None
        } else {
            Some(0)
        }
    }

    /// 层级切换(端点钳制,不循环)。
    pub fn step(&self, index: usize, step: SnapStep) -> usize {
        match step {
            SnapStep::Parent => (index + 1).min(self.hits.len().saturating_sub(1)),
            SnapStep::Child => index.saturating_sub(1),
        }
    }

    /// 平移到冻结帧坐标系(`origin` 为显示器物理原点,可为负),并裁掉
    /// 完全越界或裁剪后不足 1×1 的项;结果矩形均为非负帧坐标。
    pub fn clamped_to_frame(self, origin: (i32, i32), frame_width: u32, frame_height: u32) -> Self {
        let mut hits = Vec::with_capacity(self.hits.len());
        for mut hit in self.hits {
            let left = (i64::from(hit.rect.x) - i64::from(origin.0)).max(0);
            let top = (i64::from(hit.rect.y) - i64::from(origin.1)).max(0);
            let right = hit.rect.right() - i64::from(origin.0);
            let bottom = hit.rect.bottom() - i64::from(origin.1);
            let right = right.min(i64::from(frame_width));
            let bottom = bottom.min(i64::from(frame_height));
            if right - left < 1 || bottom - top < 1 {
                continue;
            }
            hit.rect = SnapRect {
                x: left as i32,
                y: top as i32,
                width: (right - left) as u32,
                height: (bottom - top) as u32,
            };
            hits.push(hit);
        }
        Self { hits }
    }

    /// 当前高亮项在帧坐标下的非负矩形(引擎/合成器消费)。
    pub fn frame_rect(&self, index: usize) -> Option<PhysicalRect> {
        let hit = self.hits.get(index)?;
        if hit.rect.x < 0 || hit.rect.y < 0 {
            return None;
        }
        Some(PhysicalRect {
            x: hit.rect.x as u32,
            y: hit.rect.y as u32,
            width: hit.rect.width,
            height: hit.rect.height,
        })
    }
}

/// 平台元素检测能力。检测不可用时壳仍保留自由框选;窗口级回退由窗口选择
/// 模式承担,控件级降级用 `reason_key` 走现有能力说明机制。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapCapability {
    /// 控件级与窗口级命中都可用。
    Full,
    /// 仅窗口级可用(控件级不可用/未授权);`reason_key` 为本地化说明词条。
    WindowOnly { reason_key: &'static str },
    /// 检测不可用,仅自由框选;`reason_key` 为本地化说明词条。
    Unavailable { reason_key: &'static str },
}

impl SnapCapability {
    pub fn window_level(self) -> bool {
        !matches!(self, Self::Unavailable { .. })
    }

    pub fn control_level(self) -> bool {
        matches!(self, Self::Full)
    }

    /// 降级说明词条;完整能力时为 None。
    pub fn reason_key(self) -> Option<&'static str> {
        match self {
            Self::Full => None,
            Self::WindowOnly { reason_key } | Self::Unavailable { reason_key } => Some(reason_key),
        }
    }
}

/// 平台命中 provider。实现不得 panic;检测不可用时返回 `Unavailable` 与空栈。
pub trait SnapProvider: Debug + Send + Sync {
    fn capability(&self) -> SnapCapability;

    /// 查询帧像素 (x, y) 处的命中栈,自最深控件到顶层窗口;返回矩形为
    /// 屏幕物理像素(`SnapContext::to_screen` 可换算查询点)。
    /// 不可用时返回空栈。
    fn hit(&self, context: SnapContext, x: i32, y: i32) -> SnapStack;
}

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(windows)]
pub mod windows;

/// 平台 provider 注册;每平台唯一入口,后续平台任务替换各自子模块实现。
#[cfg(windows)]
pub fn platform_provider() -> &'static dyn SnapProvider {
    windows::provider()
}

#[cfg(target_os = "macos")]
pub fn platform_provider() -> &'static dyn SnapProvider {
    macos::provider()
}

#[cfg(target_os = "linux")]
pub fn platform_provider() -> &'static dyn SnapProvider {
    linux::provider()
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn platform_provider() -> &'static dyn SnapProvider {
    &NoPlatformProvider
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
#[derive(Debug)]
struct NoPlatformProvider;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl SnapProvider for NoPlatformProvider {
    fn capability(&self) -> SnapCapability {
        SnapCapability::Unavailable {
            reason_key: "error.capture.snap_unavailable",
        }
    }

    fn hit(&self, _context: SnapContext, _x: i32, _y: i32) -> SnapStack {
        SnapStack::empty()
    }
}

/// 当前平台元素检测能力(会话层/能力说明消费)。
pub fn platform_capability() -> SnapCapability {
    platform_provider().capability()
}

/// 冻结帧坐标适配器:壳注入 provider 与显示器几何,引擎按帧坐标查询。
#[derive(Debug, Clone, Copy)]
pub struct FrameSnap {
    provider: &'static dyn SnapProvider,
    context: SnapContext,
    frame: (u32, u32),
}

impl FrameSnap {
    pub fn new(
        provider: &'static dyn SnapProvider,
        context: SnapContext,
        frame: (u32, u32),
    ) -> Self {
        Self {
            provider,
            context,
            frame,
        }
    }

    pub fn capability(self) -> SnapCapability {
        self.provider.capability()
    }

    /// 帧坐标入参;返回已平移到帧坐标并裁进帧内的命中栈。
    /// UI 线程不得调用;选区会话把查询交给 `SnapWorker`。
    pub fn hit(self, x: i32, y: i32) -> SnapStack {
        if !self.capability().window_level() {
            return SnapStack::empty();
        }
        self.provider.hit(self.context, x, y).clamped_to_frame(
            self.context.origin,
            self.frame.0,
            self.frame.1,
        )
    }

    /// 按请求查询,并原样带回代际与光标。过时与否由引擎判定。
    pub fn query(self, request: SnapRequest) -> SnapResult {
        SnapResult {
            generation: request.generation,
            cursor: request.cursor,
            stack: self.hit(request.cursor.0, request.cursor.1),
        }
    }
}

/// 一次吸附查询。代际由引擎分配;worker 只保留最新一代。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapRequest {
    pub generation: u64,
    pub cursor: (i32, i32),
}

/// worker 回传的命中。调用方只在代际与光标仍是当前值时应用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapResult {
    pub generation: u64,
    pub cursor: (i32, i32),
    pub stack: SnapStack,
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::selection::SnapWorker;

    fn hit(kind: SnapKind, x: i32, y: i32, width: u32, height: u32, label: &str) -> SnapHit {
        SnapHit {
            kind,
            rect: SnapRect::new(x, y, width, height),
            label: Some(label.into()),
        }
    }

    #[test]
    fn snap_stack_hierarchy_clamping_and_context_mapping() {
        let stack = SnapStack::new(vec![
            hit(SnapKind::Control, 120, 80, 30, 24, "ok-button"),
            hit(SnapKind::Control, 100, 60, 200, 120, "dialog"),
            hit(SnapKind::Window, 0, 0, 800, 600, "Notes"),
        ]);
        assert_eq!(stack.default_index(), Some(0));
        assert_eq!(SnapStack::empty().default_index(), None);
        assert_eq!(stack.step(0, SnapStep::Parent), 1);
        assert_eq!(stack.step(1, SnapStep::Parent), 2);
        assert_eq!(stack.step(2, SnapStep::Parent), 2);
        assert_eq!(stack.step(2, SnapStep::Child), 1);
        assert_eq!(stack.step(0, SnapStep::Child), 0);

        let multi = SnapStack::new(vec![
            hit(SnapKind::Window, -100, -50, 900, 700, "Notes"),
            hit(SnapKind::Window, -200, 0, 100, 100, "off-screen"),
            hit(SnapKind::Control, 10, 10, 20, 20, "button"),
        ]);
        let clamped = multi.clamped_to_frame((-100, -50), 800, 600);
        assert_eq!(clamped.len(), 2);
        assert_eq!(
            clamped.frame_rect(0),
            Some(PhysicalRect {
                x: 0,
                y: 0,
                width: 800,
                height: 600
            })
        );
        assert_eq!(
            clamped.frame_rect(1),
            Some(PhysicalRect {
                x: 110,
                y: 60,
                width: 20,
                height: 20
            })
        );
        assert_eq!(clamped.frame_rect(2), None);

        let context = SnapContext::new((-200, -100), (-100, -50), 2.0);
        assert_eq!(context.to_screen(10, 20), (-190, -80));
        assert_eq!(context.to_logical(20, 40), (-90, -30));
        assert_eq!(SnapContext::new((0, 0), (0, 0), 0.0).scale, 1.0);
    }

    #[test]
    fn snap_provider_capabilities_frame_snap_and_async_worker() {
        assert!(SnapCapability::Full.window_level() && SnapCapability::Full.control_level());
        assert_eq!(SnapCapability::Full.reason_key(), None);
        let window_only = SnapCapability::WindowOnly {
            reason_key: "error.capture.snap_control_unavailable",
        };
        assert!(window_only.window_level() && !window_only.control_level());
        let unavailable = SnapCapability::Unavailable {
            reason_key: "error.capture.snap_unavailable",
        };
        assert!(!unavailable.window_level() && !unavailable.control_level());

        #[derive(Debug)]
        struct TestProvider;
        impl SnapProvider for TestProvider {
            fn capability(&self) -> SnapCapability {
                SnapCapability::Full
            }
            fn hit(&self, context: SnapContext, x: i32, y: i32) -> SnapStack {
                let (sx, sy) = context.to_screen(x, y);
                SnapStack::new(vec![hit(
                    SnapKind::Window,
                    sx - 30,
                    sy - 30,
                    200,
                    100,
                    "Notes",
                )])
            }
        }
        static PROVIDER: TestProvider = TestProvider;

        let snap = FrameSnap::new(
            &PROVIDER,
            SnapContext::new((100, 50), (80, 40), 1.0),
            (400, 300),
        );
        let direct = snap.query(SnapRequest {
            generation: 7,
            cursor: (50, 40),
        });
        assert_eq!(direct.generation, 7);
        assert_eq!(direct.stack.hits()[0].rect, SnapRect::new(20, 10, 200, 100));

        let worker = SnapWorker::spawn(snap);
        worker.submit(SnapRequest {
            generation: 1,
            cursor: (50, 40),
        });
        let result = worker
            .poll_timeout(Duration::from_secs(2))
            .expect("worker must deliver snap result");
        assert_eq!(result.generation, 1);
        assert_eq!(result.stack.hits()[0].rect, SnapRect::new(20, 10, 200, 100));
    }
}
