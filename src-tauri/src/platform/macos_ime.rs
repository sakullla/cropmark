//! macOS `winit` 窗口的中文输入法（IME）桥接补丁。
//!
//! `winit 0.30.13` 的 `WinitView::insertText:replacementRange:` 仅在
//! `hasMarkedText() == true` 时派发 `WindowEvent::Ime(Ime::Commit)`。
//! 但在 macOS Sequoia+ 及搜狗、微信输入法、鼠须管（Rime）、苹果拼音中文标点
//! 等场景中，输入法常先调用 `setMarkedText:""`/`unmarkText` 或直接触发
//! `insertText:` 上屏，导致中文字符与全角标点被 `winit` 静默丢弃，随后落回
//! `create_key_event` 插入原始 ASCII 键（如空格、数字或英文逗号）。
//!
//! 此外，鼠标点击候选词上屏时不经过 `keyDown:`，`winit` 不会清空残留的
//! `marked_text`；从 `Accessory` 托盘态切换为 `Regular` 窗口态时，
//! `WinitView::set_ime_allowed(true)` 也不会主动激活 `NSTextInputContext`。
//!
//! 本模块在主线程为 `WinitView` 安装轻量级、幂等的 `insertText:replacementRange:`
//! 与 `keyDown:` 包装器：
//! 1. 仅对已注册且 `ime_allowed == true` 的窗口生效；
//! 2. 捕获 `winit` 在 `hasMarkedText() == false` 下漏掉的非 ASCII / 多字符提交并
//!    作为 `Ime::Commit` 补发给 `egui-winit`，同时吞掉当次 `keyDown:` 产生的回退
//!    ASCII 键事件；
//! 3. 鼠标点选候选词上屏后主动清理 `WinitView` 残留的组合态；
//! 4. `ime_allowed` 开启时显式激活 `NSTextInputContext` 并刷新候选框坐标。

use std::sync::Arc;

use winit::window::Window;

/// 判定 `insertText:` 在 `hasMarkedText() == false` 时的字符串是否应由桥接层补发。
///
/// 单个可打印 ASCII 字符保留给 `winit` 原生 `KeyboardInput` 路径，避免干扰英文输入
/// 与快捷键；中文汉字、全角中文标点、Emoji 以及多字符词组/语音听写上屏全部补发。
#[allow(dead_code)]
pub(crate) fn should_bridge_direct_commit(text: &str) -> bool {
    if text.is_empty() || text.chars().all(char::is_control) {
        return false;
    }
    text.chars().any(|ch| !ch.is_ascii()) || text.chars().count() > 1
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};
    use std::ffi::CStr;
    use std::mem;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::Arc;

    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{msg_send, sel, MainThreadMarker};
    use objc2_app_kit::{NSEvent, NSResponder, NSTextInputContext, NSView};
    use objc2_foundation::{NSAttributedString, NSRange, NSString};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    use super::should_bridge_direct_commit;

    type InsertTextFn = unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, NSRange);
    type KeyDownFn = unsafe extern "C-unwind" fn(&AnyObject, Sel, &NSEvent);

    struct ViewImeEntry {
        window: Arc<Window>,
        wake: Box<dyn Fn()>,
        ime_allowed: bool,
        pending_commits: VecDeque<String>,
        suppress_next_keydown: bool,
    }

    struct HookedClass {
        orig_insert_text: InsertTextFn,
        orig_key_down: Option<KeyDownFn>,
    }

    thread_local! {
        static VIEWS: RefCell<HashMap<usize, ViewImeEntry>> = RefCell::new(HashMap::new());
        static HOOKED_CLASSES: RefCell<HashMap<usize, HookedClass>> = RefCell::new(HashMap::new());
        static IN_KEY_DOWN: Cell<usize> = const { Cell::new(0) };
    }

    struct KeyDownGuard;
    impl Drop for KeyDownGuard {
        fn drop(&mut self) {
            IN_KEY_DOWN.with(|depth| depth.set(depth.get().saturating_sub(1)));
        }
    }

    fn view_ptr(window: &Window) -> Option<usize> {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        Some(appkit.ns_view.as_ptr() as usize)
    }

    fn extract_text(string: &AnyObject) -> String {
        if let Some(text) = string.downcast_ref::<NSString>() {
            return text.to_string();
        }
        if let Some(attributed) = string.downcast_ref::<NSAttributedString>() {
            return attributed.string().to_string();
        }
        String::new()
    }

    /// 沿类继承链向上查找直接实现 `insertText:replacementRange:` 的 `WinitView` 类
    /// （绕开 `accesskit_macos` 动态生成的 `AccessKitSubclassOfWinitView`）。
    fn find_winit_view_class(view: &NSView) -> Option<&'static AnyClass> {
        let obj: &AnyObject = view;
        let mut current: Option<&AnyClass> = Some(obj.class());
        while let Some(class) = current {
            let name = class.name().to_str().unwrap_or("");
            if name.contains("WinitView") && !name.starts_with("AccessKitSubclass") {
                return Some(class);
            }
            if class
                .instance_method(sel!(insertText:replacementRange:))
                .is_some()
                && class.superclass().is_none_or(|sup| {
                    sup.instance_method(sel!(insertText:replacementRange:))
                        .is_none()
                })
            {
                return Some(class);
            }
            current = class.superclass();
        }
        None
    }

    fn ensure_class_hooked(view: &NSView) {
        let Some(class) = find_winit_view_class(view) else {
            return;
        };
        let key = std::ptr::from_ref(class) as usize;
        let already = HOOKED_CLASSES.with(|map| map.borrow().contains_key(&key));
        if already {
            return;
        }
        let Some(insert_method) = class.instance_method(sel!(insertText:replacementRange:)) else {
            return;
        };
        let new_insert: Imp =
            unsafe { mem::transmute::<InsertTextFn, Imp>(hooked_insert_text) };
        let orig_insert_imp = unsafe { insert_method.set_implementation(new_insert) };
        let orig_insert_text: InsertTextFn = unsafe { mem::transmute(orig_insert_imp) };

        let orig_key_down = class.instance_method(sel!(keyDown:)).map(|key_method| {
            let new_key_down: Imp = unsafe { mem::transmute::<KeyDownFn, Imp>(hooked_key_down) };
            let orig_imp = unsafe { key_method.set_implementation(new_key_down) };
            unsafe { mem::transmute::<Imp, KeyDownFn>(orig_imp) }
        });

        HOOKED_CLASSES.with(|map| {
            map.borrow_mut().insert(
                key,
                HookedClass {
                    orig_insert_text,
                    orig_key_down,
                },
            );
        });
        let name: &CStr = class.name();
        log::info!(
            "macos IME bridge installed on view class {}",
            name.to_string_lossy()
        );
    }

    fn lookup_orig_insert(this: &AnyObject) -> Option<InsertTextFn> {
        HOOKED_CLASSES.with(|map| {
            let map = map.borrow();
            let mut current: Option<&AnyClass> = Some(this.class());
            while let Some(class) = current {
                if let Some(hook) = map.get(&(std::ptr::from_ref(class) as usize)) {
                    return Some(hook.orig_insert_text);
                }
                current = class.superclass();
            }
            None
        })
    }

    fn lookup_orig_key_down(this: &AnyObject) -> Option<KeyDownFn> {
        HOOKED_CLASSES.with(|map| {
            let map = map.borrow();
            let mut current: Option<&AnyClass> = Some(this.class());
            while let Some(class) = current {
                if let Some(hook) = map.get(&(std::ptr::from_ref(class) as usize)) {
                    return hook.orig_key_down;
                }
                current = class.superclass();
            }
            None
        })
    }

    unsafe extern "C-unwind" fn hooked_key_down(this: &AnyObject, cmd: Sel, event: &NSEvent) {
        let Some(orig) = lookup_orig_key_down(this) else {
            return;
        };
        IN_KEY_DOWN.with(|depth| depth.set(depth.get() + 1));
        let _guard = KeyDownGuard;
        unsafe { orig(this, cmd, event) };
    }

    unsafe extern "C-unwind" fn hooked_insert_text(
        this: &AnyObject,
        cmd: Sel,
        string: &AnyObject,
        replacement_range: NSRange,
    ) {
        let Some(orig) = lookup_orig_insert(this) else {
            return;
        };
        let had_marked: bool = unsafe { msg_send![this, hasMarkedText] };
        let text = catch_unwind(AssertUnwindSafe(|| extract_text(string))).unwrap_or_default();

        unsafe { orig(this, cmd, string, replacement_range) };

        let _ = catch_unwind(AssertUnwindSafe(|| {
            let ptr = std::ptr::from_ref(this) as usize;
            let in_key_down = IN_KEY_DOWN.with(|depth| depth.get() > 0);
            if had_marked {
                // 鼠标点选候选词上屏时不经过 keyDown:，winit 0.30.13 不会清空 marked_text，
                // 导致下一次按键被当成残留组合态吞掉；这里在 keyDown: 之外立即复位。
                if !in_key_down {
                    let still_marked: bool = unsafe { msg_send![this, hasMarkedText] };
                    if still_marked {
                        let _: () = unsafe { msg_send![this, unmarkText] };
                    }
                }
                return;
            }
            if !should_bridge_direct_commit(&text) {
                return;
            }
            let wakeup = VIEWS.with(|views| {
                let mut map = views.borrow_mut();
                let entry = map.get_mut(&ptr)?;
                if !entry.ime_allowed {
                    return None;
                }
                entry.pending_commits.push_back(text);
                if in_key_down {
                    entry.suppress_next_keydown = true;
                }
                entry.window.request_redraw();
                Some(Arc::clone(&entry.window))
            });
            if wakeup.is_some() {
                VIEWS.with(|views| {
                    if let Some(entry) = views.borrow().get(&ptr) {
                        (entry.wake)();
                    }
                });
            }
        }));
    }

    pub fn register_window(window: &Arc<Window>, wake: Box<dyn Fn()>) {
        let Some(ptr) = view_ptr(window) else {
            return;
        };
        let view: &NSView = unsafe { &*(ptr as *const NSView) };
        ensure_class_hooked(view);
        VIEWS.with(|views| {
            views.borrow_mut().insert(
                ptr,
                ViewImeEntry {
                    window: Arc::clone(window),
                    wake,
                    ime_allowed: false,
                    pending_commits: VecDeque::new(),
                    suppress_next_keydown: false,
                },
            );
        });
    }

    pub fn unregister_window(window: &Window) {
        let Some(ptr) = view_ptr(window) else {
            return;
        };
        VIEWS.with(|views| {
            views.borrow_mut().remove(&ptr);
        });
    }

    pub fn set_ime_allowed(window: &Window, allowed: bool) {
        let Some(ptr) = view_ptr(window) else {
            return;
        };
        let became_allowed = VIEWS.with(|views| {
            let mut map = views.borrow_mut();
            let Some(entry) = map.get_mut(&ptr) else {
                return false;
            };
            let transitioned = !entry.ime_allowed && allowed;
            entry.ime_allowed = allowed;
            if !allowed {
                entry.suppress_next_keydown = false;
            }
            transitioned
        });
        if became_allowed {
            activate_input_context(window);
        }
    }

    pub fn activate_input_context(window: &Window) {
        let Some(ptr) = view_ptr(window) else {
            return;
        };
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let view: &NSView = unsafe { &*(ptr as *const NSView) };
        if let Some(ns_window) = view.window() {
            let responder: &NSResponder = view;
            let already_first = ns_window
                .firstResponder()
                .is_some_and(|first| std::ptr::eq(&*first as *const NSResponder, responder));
            if !already_first {
                ns_window.makeFirstResponder(Some(responder));
            }
        }
        if let Some(ctx) = view.inputContext() {
            let is_current = NSTextInputContext::currentInputContext(mtm)
                .is_some_and(|current| std::ptr::eq(&*current, &*ctx));
            if !is_current {
                ctx.activate();
            }
            ctx.invalidateCharacterCoordinates();
        }
    }

    pub fn take_commits(window: &Window) -> Vec<String> {
        let Some(ptr) = view_ptr(window) else {
            return Vec::new();
        };
        VIEWS.with(|views| {
            let mut map = views.borrow_mut();
            let Some(entry) = map.get_mut(&ptr) else {
                return Vec::new();
            };
            entry.pending_commits.drain(..).collect()
        })
    }

    pub fn consume_suppressed_keydown(window: &Window) -> bool {
        let Some(ptr) = view_ptr(window) else {
            return false;
        };
        VIEWS.with(|views| {
            let mut map = views.borrow_mut();
            let Some(entry) = map.get_mut(&ptr) else {
                return false;
            };
            std::mem::take(&mut entry.suppress_next_keydown)
        })
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::Arc;
    use winit::window::Window;

    pub fn register_window(_window: &Arc<Window>, _wake: Box<dyn Fn()>) {}
    pub fn unregister_window(_window: &Window) {}
    pub fn set_ime_allowed(_window: &Window, _allowed: bool) {}
    pub fn activate_input_context(_window: &Window) {}
    pub fn take_commits(_window: &Window) -> Vec<String> {
        Vec::new()
    }
    pub fn consume_suppressed_keydown(_window: &Window) -> bool {
        false
    }
}

pub fn register_window(window: &Arc<Window>, wake: Box<dyn Fn()>) {
    imp::register_window(window, wake);
}

pub fn unregister_window(window: &Window) {
    imp::unregister_window(window);
}

pub fn set_ime_allowed(window: &Window, allowed: bool) {
    imp::set_ime_allowed(window, allowed);
}

#[allow(dead_code)]
pub fn activate_input_context(window: &Window) {
    imp::activate_input_context(window);
}

pub fn take_commits(window: &Window) -> Vec<String> {
    imp::take_commits(window)
}

pub fn consume_suppressed_keydown(window: &Window) -> bool {
    imp::consume_suppressed_keydown(window)
}

#[cfg(test)]
mod tests {
    use super::should_bridge_direct_commit;

    #[test]
    fn direct_commit_bridges_cjk_punctuation_emoji_and_phrases_only() {
        assert!(should_bridge_direct_commit("你"));
        assert!(should_bridge_direct_commit("你好世界"));
        assert!(should_bridge_direct_commit("，"));
        assert!(should_bridge_direct_commit("。"));
        assert!(should_bridge_direct_commit("！"));
        assert!(should_bridge_direct_commit("😀"));
        assert!(should_bridge_direct_commit("hello world"));

        assert!(!should_bridge_direct_commit(""));
        assert!(!should_bridge_direct_commit("a"));
        assert!(!should_bridge_direct_commit("A"));
        assert!(!should_bridge_direct_commit("1"));
        assert!(!should_bridge_direct_commit(" "));
        assert!(!should_bridge_direct_commit(","));
        assert!(!should_bridge_direct_commit("\r"));
        assert!(!should_bridge_direct_commit("\n"));
        assert!(!should_bridge_direct_commit("\t"));
        assert!(!should_bridge_direct_commit("\x1b"));
    }
}
