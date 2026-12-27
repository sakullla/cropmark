//! macOS Dock 菜单与退出回调。
//!
//! 菜单结构来自 [`crate::system::menu::dock_menu`]，方法补到 winit 当前的
//! `NSApplication.delegate` 类，动作走 `system::menu::dispatch`。
//!
//! 系统仍会在菜单末尾加上「选项」和「退出」，所以这里不再放第二个退出项。
//! Command-Q 与 Dock「退出」都进 `applicationShouldTerminate:`：投递
//! `MenuCommand::Quit`，随后返回 cancel，让 AppKit 不要自己去关窗口。

#[cfg(target_os = "macos")]
const TERMINATE_CANCEL: usize = 0;
/// AppKit `NSApplicationTerminateReply`:交给系统立刻退出。
#[cfg(target_os = "macos")]
const TERMINATE_NOW: usize = 1;

/// 能走宿主退出链时取消 AppKit 的退出,避免它接着关窗口。
#[cfg(target_os = "macos")]
fn dock_quit_reply(can_exit: bool) -> usize {
    if can_exit {
        TERMINATE_CANCEL
    } else {
        TERMINATE_NOW
    }
}

#[cfg(target_os = "macos")]
fn dispatch_dock_id(id: &str) {
    crate::system::menu::dispatch_id(id);
}

#[cfg(target_os = "macos")]
mod native {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, NSObject, Sel};
    use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly, Message};
    use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
    use objc2_foundation::NSString;
    use crate::system::menu::{self, MenuCommand, MenuEntry, MenuNode, MenuSubmenu};

    use super::{dispatch_dock_id, dock_quit_reply};

    static NATIVE_INSTALLED: AtomicBool = AtomicBool::new(false);

    thread_local! {
        static DOCK_TARGET: RefCell<Option<Retained<DockMenuTarget>>> = const { RefCell::new(None) };
        static DOCK_MENU: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
    }

    // 菜单项的 target。NSMenuItem.target 是弱引用,实例必须留在 DOCK_TARGET 里。
    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "CropmarkDockMenuTarget"]
        #[thread_kind = MainThreadOnly]
        struct DockMenuTarget;

        impl DockMenuTarget {
            #[unsafe(method(activate:))]
            fn activate(&self, item: &NSMenuItem) {
                let Some(object) = item.representedObject() else {
                    return;
                };
                let Ok(text) = object.downcast::<NSString>() else {
                    return;
                };
                let id = text.to_string();
                if id.is_empty() {
                    return;
                }
                dispatch_dock_id(&id);
            }
        }
    );

    /// native 壳：方法补到当前 NSApplication 委托类。
    pub(crate) fn install_native() {
        if NATIVE_INSTALLED.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            log::warn!("dock menu failed kind=thread");
            return;
        };
        let application = NSApplication::sharedApplication(mtm);
        let Some(delegate) = application.delegate() else {
            log::warn!("dock menu failed kind=delegate");
            return;
        };
        let delegate: &AnyObject = delegate.as_ref();
        add_delegate_methods(delegate.class());
        init_target();
    }

    fn init_target() {
        if let Some(mtm) = MainThreadMarker::new() {
            let _ = menu_target(mtm);
        }
    }

    fn add_delegate_methods(class: &AnyClass) {
        // SAFETY: 类是宿主当前注册的应用委托。sel/imp/types 描述一个尚未
        // 存在的实例方法,不替换已有实现。
        let added = unsafe {
            objc2::ffi::class_addMethod(
                std::ptr::from_ref(class).cast_mut(),
                sel!(applicationDockMenu:),
                menu_imp(application_dock_menu),
                c"@@:@".as_ptr(),
            )
        };
        if !added.as_bool() {
            log::warn!("dock menu failed kind=menu");
        }
        let added = unsafe {
            objc2::ffi::class_addMethod(
                std::ptr::from_ref(class).cast_mut(),
                sel!(applicationShouldTerminate:),
                terminate_imp(application_should_terminate),
                c"Q@:@".as_ptr(),
            )
        };
        if !added.as_bool() {
            log::warn!("dock menu failed kind=terminate");
        }
        let added = unsafe {
            objc2::ffi::class_addMethod(
                std::ptr::from_ref(class).cast_mut(),
                sel!(applicationShouldHandleReopen:hasVisibleWindows:),
                reopen_imp(application_should_handle_reopen),
                c"B@:@B".as_ptr(),
            )
        };
        if !added.as_bool() {
            log::warn!("dock menu failed kind=reopen");
        }
    }

    fn menu_imp(
        func: unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> *mut AnyObject,
    ) -> Imp {
        // SAFETY: 函数指针与 Imp 同宽。类型串 @@:@ 对应该签名。
        unsafe { std::mem::transmute(func) }
    }

    fn terminate_imp(
        func: unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> usize,
    ) -> Imp {
        // SAFETY: 函数指针与 Imp 同宽。类型串 Q@:@ 对应 NSUInteger 返回值。
        unsafe { std::mem::transmute(func) }
    }

    fn reopen_imp(
        func: unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, Bool) -> Bool,
    ) -> Imp {
        // SAFETY: 函数指针与 Imp 同宽。类型串 B@:@B 对应 BOOL 返回值与参数。
        unsafe { std::mem::transmute(func) }
    }

    unsafe extern "C-unwind" fn application_dock_menu(
        _this: &AnyObject,
        _cmd: Sel,
        _sender: &AnyObject,
    ) -> *mut AnyObject {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(build_dock_menu)) {
            Ok(ptr) => ptr,
            Err(_) => {
                log::warn!("dock menu failed kind=build");
                std::ptr::null_mut()
            }
        }
    }

    unsafe extern "C-unwind" fn application_should_terminate(
        _this: &AnyObject,
        _cmd: Sel,
        _sender: &AnyObject,
    ) -> usize {
        menu::dispatch(MenuCommand::Quit);
        dock_quit_reply(true)
    }

    unsafe extern "C-unwind" fn application_should_handle_reopen(
        _this: &AnyObject,
        _cmd: Sel,
        _sender: &AnyObject,
        _has_visible_windows: Bool,
    ) -> Bool {
        menu::dispatch(MenuCommand::Reopen);
        Bool::YES
    }

    fn build_dock_menu() -> *mut AnyObject {
        let Some(mtm) = MainThreadMarker::new() else {
            log::warn!("dock menu failed kind=thread");
            return std::ptr::null_mut();
        };
        let state = menu::state();
        let target = menu_target(mtm);
        let root = new_menu(mtm, "Cropmark");
        for item in render_nodes(mtm, &target, &menu::dock_menu(&state)) {
            root.addItem(&item);
        }
        store_menu(root)
    }

    fn render_nodes(
        mtm: MainThreadMarker,
        target: &DockMenuTarget,
        nodes: &[MenuNode],
    ) -> Vec<Retained<NSMenuItem>> {
        let mut items = Vec::new();
        for node in nodes {
            match node {
                MenuNode::Separator => items.push(NSMenuItem::separatorItem(mtm)),
                MenuNode::Item(entry) => items.push(action_item(mtm, target, entry)),
                MenuNode::Submenu(submenu) => {
                    let submenu_menu = render_submenu(mtm, target, submenu);
                    items.push(submenu_item(mtm, submenu, &submenu_menu));
                }
            }
        }
        items
    }

    fn render_submenu(
        mtm: MainThreadMarker,
        target: &DockMenuTarget,
        submenu: &MenuSubmenu,
    ) -> Retained<NSMenu> {
        let menu = new_menu(mtm, &submenu.label);
        for item in render_nodes(mtm, target, &submenu.items) {
            menu.addItem(&item);
        }
        menu
    }

    fn new_menu(mtm: MainThreadMarker, title: &str) -> Retained<NSMenu> {
        let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title));
        menu.setAutoenablesItems(false);
        menu
    }

    fn action_item(
        mtm: MainThreadMarker,
        target: &DockMenuTarget,
        entry: &MenuEntry,
    ) -> Retained<NSMenuItem> {
        // 键等效留空。热键文本只写在标题里,避免和全局热键各触发一次。
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(&entry.label),
                Some(sel!(activate:)),
                &NSString::from_str(""),
            )
        };
        let represented = NSString::from_str(&entry.id);
        // SAFETY: target 是 CropmarkDockMenuTarget,由 DOCK_TARGET 持有;
        // 菜单项对 target 只做弱引用。representedObject 会保留这份 NSString。
        unsafe {
            item.setTarget(Some(as_object(target)));
            item.setRepresentedObject(Some(as_object(&*represented)));
        }
        item.setEnabled(entry.enabled);
        item
    }

    fn submenu_item(
        mtm: MainThreadMarker,
        submenu: &MenuSubmenu,
        menu: &NSMenu,
    ) -> Retained<NSMenuItem> {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(&submenu.label),
                None,
                &NSString::from_str(""),
            )
        };
        item.setSubmenu(Some(menu));
        item.setEnabled(submenu.enabled);
        item
    }

    fn menu_target(mtm: MainThreadMarker) -> Retained<DockMenuTarget> {
        if let Some(existing) = DOCK_TARGET.with(|slot| slot.borrow().clone()) {
            return existing;
        }
        let allocated = mtm.alloc::<DockMenuTarget>().set_ivars(());
        let created: Retained<DockMenuTarget> = unsafe { msg_send![super(allocated), init] };
        DOCK_TARGET.with(|slot| {
            *slot.borrow_mut() = Some(created.clone());
        });
        created
    }

    fn store_menu(menu: Retained<NSMenu>) -> *mut AnyObject {
        // AppKit 不保留 applicationDockMenu: 的返回值。菜单要活到下次右键。
        let ptr = Retained::as_ptr(&menu).cast::<AnyObject>().cast_mut();
        DOCK_MENU.with(|slot| {
            *slot.borrow_mut() = Some(menu);
        });
        ptr
    }

    fn as_object(object: &impl Message) -> &AnyObject {
        // SAFETY: 这是一个 Objective-C 对象,指针指向同一实例。
        unsafe { &*std::ptr::from_ref(object).cast::<AnyObject>() }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::install_native;
