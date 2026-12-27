//! Windows 单实例:命名互斥量 + 隐藏消息窗(ADR-1)。

use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HANDLE,
    HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowW, PostMessageW, RegisterClassW,
    SendMessageTimeoutW, SMTO_ABORTIFHUNG, WINDOW_STYLE, WM_APP, WM_COPYDATA, WNDCLASSW,
    WS_EX_TOOLWINDOW,
};

use super::{instance_key, LaunchHandler, SecondLaunch};

const MESSAGE_WINDOW_CLASS: &str = "CropmarkSingleInstanceWindow";
const FIND_WINDOW_TIMEOUT: Duration = Duration::from_millis(500);
const FIND_WINDOW_POLL: Duration = Duration::from_millis(25);
const FORWARD_TIMEOUT_MS: u32 = 2000;
const LAUNCH_MESSAGE: u32 = WM_APP + 1;

static CALLBACK: Mutex<Option<LaunchHandler>> = Mutex::new(None);
static PENDING: Mutex<Option<SecondLaunch>> = Mutex::new(None);

pub struct Primary {
    mutex: HANDLE,
    window: HWND,
}

impl Drop for Primary {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.window);
            let _ = CloseHandle(self.mutex);
        }
    }
}

pub fn acquire(app_id: &str, handler: LaunchHandler) -> Result<super::Acquire, String> {
    *lock(&CALLBACK) = Some(handler);

    let name = mutex_name(app_id);
    let name_wide = wide(&name);
    let (mutex, already_exists) = unsafe {
        SetLastError(ERROR_SUCCESS);
        let mutex = CreateMutexW(None, false, PCWSTR::from_raw(name_wide.as_ptr()))
            .map_err(|error| format!("无法创建实例互斥量 {name}:{error}"))?;
        (mutex, GetLastError() == ERROR_ALREADY_EXISTS)
    };

    if already_exists {
        unsafe {
            let _ = CloseHandle(mutex);
        }
        forward_launch(app_id);
        return Ok(super::Acquire::Forwarded);
    }

    match create_message_window(app_id) {
        Ok(window) => Ok(super::Acquire::Primary(Primary { mutex, window })),
        Err(error) => {
            unsafe {
                let _ = CloseHandle(mutex);
            }
            Err(format!("无法创建实例消息窗口:{error}"))
        }
    }
}

fn mutex_name(app_id: &str) -> String {
    format!("Local\\{}", instance_key(app_id))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn create_message_window(app_id: &str) -> windows::core::Result<HWND> {
    let class_name = wide(MESSAGE_WINDOW_CLASS);
    let title = wide(&instance_key(app_id));
    let module = unsafe { GetModuleHandleW(PCWSTR::null())? };
    let instance = HINSTANCE(module.0);
    let class = WNDCLASSW {
        hInstance: instance,
        lpfnWndProc: Some(message_window_proc),
        lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&class);
    }
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }
}

unsafe extern "system" fn message_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_COPYDATA => {
            unsafe { copy_launch_payload(lparam) };
            let _ = unsafe { PostMessageW(Some(window), LAUNCH_MESSAGE, WPARAM(0), LPARAM(0)) };
            LRESULT(1)
        }
        LAUNCH_MESSAGE => {
            dispatch_pending();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

unsafe fn copy_launch_payload(lparam: LPARAM) {
    let pointer = lparam.0 as *const COPYDATASTRUCT;
    if pointer.is_null() {
        return;
    }
    let data = unsafe { &*pointer };
    if data.lpData.is_null() || data.cbData == 0 {
        return;
    }
    let bytes =
        unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) };
    if let Some(launch) = SecondLaunch::from_bytes(bytes) {
        *lock(&PENDING) = Some(launch);
    }
}

fn dispatch_pending() {
    let Some(launch) = lock(&PENDING).take() else {
        return;
    };
    if let Some(handler) = lock(&CALLBACK).clone() {
        handler(launch);
    }
}

fn forward_launch(app_id: &str) {
    let payload = SecondLaunch::current().to_bytes();
    let _ = send_payload(app_id, &payload);
}

fn send_payload(app_id: &str, payload: &[u8]) -> bool {
    let Some(window) = find_message_window(app_id) else {
        return false;
    };
    let data = COPYDATASTRUCT {
        dwData: 0,
        cbData: payload.len() as u32,
        lpData: payload.as_ptr() as *mut c_void,
    };
    unsafe {
        let _ = SendMessageTimeoutW(
            window,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            FORWARD_TIMEOUT_MS,
            None,
        );
    }
    true
}

fn find_message_window(app_id: &str) -> Option<HWND> {
    let class_name = wide(MESSAGE_WINDOW_CLASS);
    let title = wide(&instance_key(app_id));
    let deadline = Instant::now() + FIND_WINDOW_TIMEOUT;
    loop {
        let found = unsafe {
            FindWindowW(
                PCWSTR::from_raw(class_name.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
            )
        };
        if let Ok(window) = found {
            return Some(window);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(FIND_WINDOW_POLL);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
