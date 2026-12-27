//! 把产品窗口抬到其它应用前面（macOS Accessory/Regular 策略切换）。

/// native 壳显示产品窗口时把进程提升为 Regular 并激活；非 macOS 为空实现。
pub fn native_promote() {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

        let Some(mtm) = MainThreadMarker::new() else {
            log::warn!("native activation promote skipped kind=thread");
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        if !app.setActivationPolicy(NSApplicationActivationPolicy::Regular) {
            log::warn!("native activation promote failed");
        }
        app.activate();
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
}

/// native 壳没有产品窗口且没有选区壳时退回托盘常驻（Accessory）。
pub fn native_demote() {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        if !app.setActivationPolicy(NSApplicationActivationPolicy::Accessory) {
            log::warn!("native activation demote failed");
        }
    }
}

/// 仅在既没有产品窗口、也没有选区壳时才应退回托盘常驻。
pub fn should_demote(product_ui_visible: bool, shell_active: bool) -> bool {
    !product_ui_visible && !shell_active
}

/// macOS 上用户从 Dock / 启动台 / 访达启动时打开设置。登录项启动保持只进托盘。
pub fn should_open_settings_on_launch(macos: bool, launched_at_login: bool) -> bool {
    macos && !launched_at_login
}

/// `kAEOpenApplication` 带 `keyAELaunchedAsLogInItem` 时是登录项启动。
pub fn is_login_launch(event_id: Option<u32>, login_flag_present: bool) -> bool {
    const OPEN_APPLICATION: u32 = u32::from_be_bytes(*b"oapp");
    event_id == Some(OPEN_APPLICATION) && login_flag_present
}

/// 当前进程是否由登录项拉起。非 macOS 恒为否。读不到事件时按用户启动处理。
pub fn launched_at_login() -> bool {
    #[cfg(target_os = "macos")]
    {
        launched_at_login_macos()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
fn launched_at_login_macos() -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    const OPEN_APPLICATION: u32 = u32::from_be_bytes(*b"oapp");
    const PROP_DATA: u32 = u32::from_be_bytes(*b"prdt");
    const LOGIN_ITEM: u32 = u32::from_be_bytes(*b"lgit");

    unsafe {
        let Some(cls) = AnyClass::get(c"NSAppleEventManager") else {
            return false;
        };
        let manager: *mut AnyObject = msg_send![cls, sharedAppleEventManager];
        if manager.is_null() {
            return false;
        }
        let event: *mut AnyObject = msg_send![manager, currentAppleEvent];
        if event.is_null() {
            return false;
        }
        let event_id: u32 = msg_send![event, eventID];
        if event_id != OPEN_APPLICATION {
            return false;
        }
        let direct: *mut AnyObject = msg_send![event, paramDescriptorForKeyword: LOGIN_ITEM];
        if !direct.is_null() {
            return true;
        }
        let prop: *mut AnyObject = msg_send![event, paramDescriptorForKeyword: PROP_DATA];
        if prop.is_null() {
            return false;
        }
        let flag: *mut AnyObject = msg_send![prop, paramDescriptorForKeyword: LOGIN_ITEM];
        is_login_launch(Some(event_id), !flag.is_null())
    }
}
