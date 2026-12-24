//! 三端原生文件拖出（Native File Drag-Out，R2）。
//!
//! 将已落盘或临时物化在 `export_temp` 中的图片文件作为系统标准文件对象拖放到
//! 聊天软件、浏览器、文档编辑器或系统文件管理器：
//! - Windows：COM `IDataObject` (`CF_HDROP`) + `IDropSource` + `OleInitialize` + `DoDragDrop`
//! - macOS：`NSView::beginDraggingSessionWithItems:event:source:` (`NSURL` + `NSDraggingItem`)
//! - Linux X11：XDND v5 源协议（`XdndSelection` + `text/uri-list`）
//! - Linux 纯 Wayland：优雅返回 [`DragOutOutcome::Unsupported`]，不崩溃，调用方提示使用「复制为文件」或「快速保存」

use std::path::PathBuf;
use std::time::{Duration, Instant};

use winit::window::Window;

/// 发起原生文件拖出后的结果状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragOutOutcome {
    /// 拖拽会话已结束；`dropped` 表示目标应用接受了本次投放。
    Completed { dropped: bool },
    /// 当前桌面会话不支持原生文件拖出（例如纯 Wayland）。
    #[cfg_attr(windows, allow(dead_code))]
    Unsupported,
}

/// 当前平台会话是否支持原生文件拖出。
#[allow(dead_code)]
pub fn is_supported() -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("DISPLAY").is_some()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// 从指定原生窗口发起标准文件拖出。调用前路径必须已实际存在。
pub fn start_file_drag(window: &Window, paths: &[PathBuf]) -> Result<DragOutOutcome, String> {
    if paths.is_empty() || paths.iter().any(|path| !path.is_file()) {
        return Err(crate::i18n::t("error.capture.drag_out_failed"));
    }
    #[cfg(windows)]
    {
        let _ = window;
        windows::start_file_drag(paths)
    }
    #[cfg(target_os = "macos")]
    {
        macos::start_file_drag(window, paths)
    }
    #[cfg(target_os = "linux")]
    {
        linux::start_file_drag(window, paths)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = window;
        Ok(DragOutOutcome::Unsupported)
    }
}

#[cfg(windows)]
mod windows {
    use std::cell::Cell;
    use std::mem::ManuallyDrop;
    use std::path::{Path, PathBuf};
    use std::ptr;

    use windows_core::{implement, BOOL, HRESULT};
    use windows::Win32::Foundation::{
        GlobalFree, DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP,
        DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC, E_NOTIMPL, OLE_E_ADVISENOTSUPPORTED,
        S_FALSE, S_OK,
    };
    use windows::Win32::System::Com::{
        IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumFORMATETC_Impl,
        IEnumSTATDATA, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0,
        TYMED_HGLOBAL,
    };
    use windows::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
    };
    use windows::Win32::System::Ole::{
        DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, OleUninitialize, CF_HDROP,
        DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE,
    };
    use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};

    use super::DragOutOutcome;

    fn hdrop_format() -> FORMATETC {
        FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        }
    }

    fn matches_hdrop(fmt: *const FORMATETC) -> bool {
        if fmt.is_null() {
            return false;
        }
        // SAFETY: caller passes a valid COM `FORMATETC` pointer.
        let fmt = unsafe { &*fmt };
        fmt.cfFormat == CF_HDROP.0
            && (fmt.dwAspect & DVASPECT_CONTENT.0) != 0
            && (fmt.tymed & TYMED_HGLOBAL.0 as u32) != 0
    }

    #[implement(IEnumFORMATETC)]
    struct SingleFormatEnum {
        index: Cell<u32>,
    }

    impl IEnumFORMATETC_Impl for SingleFormatEnum_Impl {
        fn Next(&self, celt: u32, rgelt: *mut FORMATETC, pceltfetched: *mut u32) -> HRESULT {
            if rgelt.is_null() {
                return windows::Win32::Foundation::E_POINTER;
            }
            let current = self.index.get();
            if celt == 0 {
                if !pceltfetched.is_null() {
                    unsafe { *pceltfetched = 0 };
                }
                return S_OK;
            }
            if current == 0 {
                unsafe {
                    *rgelt = hdrop_format();
                    if !pceltfetched.is_null() {
                        *pceltfetched = 1;
                    }
                }
                self.index.set(1);
                if celt == 1 {
                    S_OK
                } else {
                    S_FALSE
                }
            } else {
                if !pceltfetched.is_null() {
                    unsafe { *pceltfetched = 0 };
                }
                S_FALSE
            }
        }

        fn Skip(&self, celt: u32) -> windows::core::Result<()> {
            let next = self.index.get().saturating_add(celt);
            if next <= 1 {
                self.index.set(next);
                Ok(())
            } else {
                self.index.set(1);
                Err(S_FALSE.into())
            }
        }

        fn Reset(&self) -> windows::core::Result<()> {
            self.index.set(0);
            Ok(())
        }

        fn Clone(&self) -> windows::core::Result<IEnumFORMATETC> {
            Ok(SingleFormatEnum {
                index: Cell::new(self.index.get()),
            }
            .into())
        }
    }

    #[implement(IDataObject)]
    struct FileDataObject {
        payload: Vec<u8>,
    }

    impl IDataObject_Impl for FileDataObject_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            if !matches_hdrop(pformatetcin) {
                return Err(DV_E_FORMATETC.into());
            }
            unsafe {
                let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, self.payload.len())?;
                let locked = GlobalLock(hmem);
                if locked.is_null() {
                    let _ = GlobalFree(Some(hmem));
                    return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
                }
                ptr::copy_nonoverlapping(
                    self.payload.as_ptr(),
                    locked as *mut u8,
                    self.payload.len(),
                );
                let _ = GlobalUnlock(hmem);
                Ok(STGMEDIUM {
                    tymed: TYMED_HGLOBAL.0 as u32,
                    u: STGMEDIUM_0 { hGlobal: hmem },
                    pUnkForRelease: ManuallyDrop::new(None),
                })
            }
        }

        fn GetDataHere(
            &self,
            _pformatetcin: *const FORMATETC,
            _pmedium: *mut STGMEDIUM,
        ) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
            if matches_hdrop(pformatetc) {
                S_OK
            } else {
                DV_E_FORMATETC
            }
        }

        fn GetCanonicalFormatEtc(
            &self,
            _pformatectin: *const FORMATETC,
            pformatetcout: *mut FORMATETC,
        ) -> HRESULT {
            if !pformatetcout.is_null() {
                unsafe {
                    (*pformatetcout).ptd = ptr::null_mut();
                }
            }
            DATA_S_SAMEFORMATETC
        }

        fn SetData(
            &self,
            _pformatetc: *const FORMATETC,
            _pmedium: *const STGMEDIUM,
            _frelease: BOOL,
        ) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
            if dwdirection == DATADIR_GET.0 as u32 {
                Ok(SingleFormatEnum {
                    index: Cell::new(0),
                }
                .into())
            } else {
                Err(E_NOTIMPL.into())
            }
        }

        fn DAdvise(
            &self,
            _pformatetc: *const FORMATETC,
            _advf: u32,
            _padvsink: windows::core::Ref<'_, IAdviseSink>,
        ) -> windows::core::Result<u32> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }

        fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }

        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
    }

    #[implement(IDropSource)]
    struct FileDropSource;

    impl IDropSource_Impl for FileDropSource_Impl {
        fn QueryContinueDrag(
            &self,
            fescapepressed: BOOL,
            grfkeystate: MODIFIERKEYS_FLAGS,
        ) -> HRESULT {
            if fescapepressed.as_bool() {
                return DRAGDROP_S_CANCEL;
            }
            if (grfkeystate.0 & MK_LBUTTON.0) == 0 {
                return DRAGDROP_S_DROP;
            }
            S_OK
        }

        fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    pub(super) fn start_file_drag(paths: &[PathBuf]) -> Result<DragOutOutcome, String> {
        let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let payload = crate::clipboard::windows::build_dropfiles_payload(&refs)
            .map_err(|err| err.user_message())?;

        // SAFETY: STA OLE initialization paired with OleUninitialize on success.
        let ole_init = unsafe { OleInitialize(None) };
        let should_uninit = ole_init.is_ok();
        let data_object: IDataObject = FileDataObject { payload }.into();
        let drop_source: IDropSource = FileDropSource.into();
        let mut effect = DROPEFFECT_NONE;
        let hr = unsafe {
            DoDragDrop(
                &data_object,
                &drop_source,
                DROPEFFECT_COPY | DROPEFFECT_LINK,
                &mut effect,
            )
        };
        if should_uninit {
            unsafe { OleUninitialize() };
        }
        let dropped = hr == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE;
        log::info!("dnd drag_out finished dropped={dropped}");
        Ok(DragOutOutcome::Completed { dropped })
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::path::PathBuf;

    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::{define_class, msg_send, AnyThread, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession,
        NSDraggingSource, NSPasteboardWriting, NSView, NSWorkspace,
    };
    use objc2_foundation::{
        NSArray, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    use super::DragOutOutcome;

    thread_local! {
        // AppKit 拖拽会话在 RunLoop 上异步运行，主线程槽位保活委托对象，避免函数返回后立即 Drop。
        static DRAG_SOURCE: RefCell<Option<Retained<FileDragSource>>> = const { RefCell::new(None) };
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "CropmarkFileDragSource"]
        struct FileDragSource;

        unsafe impl NSObjectProtocol for FileDragSource {}

        unsafe impl NSDraggingSource for FileDragSource {
            #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
            fn source_operation_mask(
                &self,
                _session: &NSDraggingSession,
                _context: NSDraggingContext,
            ) -> NSDragOperation {
                NSDragOperation::Copy
            }
        }
    );

    impl FileDragSource {
        fn shared(mtm: MainThreadMarker) -> Retained<Self> {
            if let Some(existing) = DRAG_SOURCE.with(|slot| slot.borrow().clone()) {
                return existing;
            }
            let allocated = mtm.alloc::<Self>().set_ivars(());
            // SAFETY: `FileDragSource` inherits directly from `NSObject` with unit ivars
            // already initialized via `set_ivars(())`.
            let created: Retained<Self> = unsafe { msg_send![super(allocated), init] };
            DRAG_SOURCE.with(|slot| {
                *slot.borrow_mut() = Some(created.clone());
            });
            created
        }
    }

    pub(super) fn start_file_drag(
        window: &Window,
        paths: &[PathBuf],
    ) -> Result<DragOutOutcome, String> {
        let Some(mtm) = MainThreadMarker::new() else {
            return Err(crate::i18n::t("error.capture.drag_out_failed"));
        };
        let handle = window
            .window_handle()
            .map_err(|_| crate::i18n::t("error.capture.drag_out_failed"))?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Ok(DragOutOutcome::Unsupported);
        };
        let app = NSApplication::sharedApplication(mtm);
        let Some(event) = app.currentEvent() else {
            return Err(crate::i18n::t("error.capture.drag_out_failed"));
        };
        // SAFETY: `appkit.ns_view` is the valid `NSView` owned by the live winit window.
        let view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
        let workspace = NSWorkspace::sharedWorkspace();
        let location = view.convertPoint_fromView(event.locationInWindow(), None);
        let mut items: Vec<Retained<NSDraggingItem>> = Vec::with_capacity(paths.len());
        for path in paths {
            let Some(path_str) = path.to_str() else {
                continue;
            };
            let ns_path = NSString::from_str(path_str);
            let url = NSURL::fileURLWithPath(&ns_path);
            let writer = ProtocolObject::<dyn NSPasteboardWriting>::from_retained(url);
            let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), &writer);
            let icon = workspace.iconForFile(&ns_path);
            let frame = NSRect::new(
                NSPoint::new(location.x - 24.0, location.y - 24.0),
                NSSize::new(48.0, 48.0),
            );
            // SAFETY: `icon` is a valid `NSImage` returned by `NSWorkspace::iconForFile:`,
            // matching AppKit's documented `NSImage` / `CGImageRef` requirement for `contents`.
            unsafe {
                item.setDraggingFrame_contents(frame, Some(&icon));
            }
            items.push(item);
        }
        if items.is_empty() {
            return Err(crate::i18n::t("error.capture.drag_out_failed"));
        }
        let array = NSArray::from_retained_slice(&items);
        let source = FileDragSource::shared(mtm);
        let source_proto = ProtocolObject::from_ref(&*source);
        let _session = view.beginDraggingSessionWithItems_event_source(&array, &event, source_proto);
        log::info!("dnd drag_out started macos count={}", items.len());
        Ok(DragOutOutcome::Completed { dropped: true })
    }
}

/// X11 拖拽事件循环的安全时间上限与状态判定（跨平台纯逻辑，便于单测回归）。
#[allow(dead_code)]
const X11_DROP_FINISH_TIMEOUT: Duration = Duration::from_secs(2);
#[allow(dead_code)]
const X11_MAX_DRAG_DURATION: Duration = Duration::from_secs(30);
#[allow(dead_code)]
const X11_POINTER_POLL_INTERVAL: Duration = Duration::from_millis(32);

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum X11DragTickDecision {
    Continue,
    ReleasePointer,
    CancelAndExit,
    FinishExit,
}

#[allow(dead_code)]
fn evaluate_x11_drag_tick(
    started_at: Instant,
    drop_sent_at: Option<Instant>,
    now: Instant,
    button1_held: Option<bool>,
    escape_pressed: bool,
) -> X11DragTickDecision {
    if let Some(sent_at) = drop_sent_at {
        return if now.saturating_duration_since(sent_at) >= X11_DROP_FINISH_TIMEOUT {
            X11DragTickDecision::FinishExit
        } else {
            X11DragTickDecision::Continue
        };
    }
    if escape_pressed || now.saturating_duration_since(started_at) >= X11_MAX_DRAG_DURATION {
        return X11DragTickDecision::CancelAndExit;
    }
    if button1_held != Some(true) {
        return X11DragTickDecision::ReleasePointer;
    }
    X11DragTickDecision::Continue
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use winit::window::Window;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        self, AtomEnum, ClientMessageData, ClientMessageEvent, ConnectionExt as XprotoExt,
        EventMask, GrabMode, GrabStatus, KeyButMask, PropMode, WindowClass,
    };
    use x11rb::protocol::Event;
    use x11rb::wrapper::ConnectionExt as WrapperExt;

    use super::{
        evaluate_x11_drag_tick, DragOutOutcome, X11DragTickDecision, X11_POINTER_POLL_INTERVAL,
    };

    fn resolve_escape_keycode(conn: &impl Connection) -> u8 {
        const XK_ESCAPE: u32 = 0xff1b;
        let setup = conn.setup();
        let min = setup.min_keycode;
        let count = setup.max_keycode.saturating_sub(min).saturating_add(1);
        if let Ok(cookie) = conn.get_keyboard_mapping(min, count) {
            if let Ok(reply) = cookie.reply() {
                let per = reply.keysyms_per_keycode as usize;
                if per > 0 {
                    for i in 0..(count as usize) {
                        let start = i * per;
                        let end = (start + per).min(reply.keysyms.len());
                        if reply.keysyms[start..end].contains(&XK_ESCAPE) {
                            return min.saturating_add(i as u8);
                        }
                    }
                }
            }
        }
        9
    }

    pub(super) fn start_file_drag(
        _window: &Window,
        paths: &[PathBuf],
    ) -> Result<DragOutOutcome, String> {
        if std::env::var_os("DISPLAY").is_none() {
            return Ok(DragOutOutcome::Unsupported);
        }
        let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let uri_list = crate::clipboard::format_uri_list(&refs);
        if uri_list.is_empty() {
            return Err(crate::i18n::t("error.capture.drag_out_failed"));
        }
        let (conn, screen_num) =
            x11rb::connect(None).map_err(|_| crate::i18n::t("error.capture.drag_out_failed"))?;
        let screen = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| crate::i18n::t("error.capture.drag_out_failed"))?;
        let root = screen.root;
        let intern = |name: &[u8]| -> Option<u32> {
            conn.intern_atom(false, name)
                .ok()?
                .reply()
                .ok()
                .map(|r| r.atom)
                .filter(|a| *a != 0)
        };
        let (
            Some(xdnd_selection),
            Some(xdnd_aware),
            Some(xdnd_enter),
            Some(xdnd_position),
            Some(xdnd_status),
            Some(xdnd_leave),
            Some(xdnd_drop),
            Some(xdnd_finished),
            Some(xdnd_action_copy),
            Some(uri_atom),
        ) = (
            intern(b"XdndSelection"),
            intern(b"XdndAware"),
            intern(b"XdndEnter"),
            intern(b"XdndPosition"),
            intern(b"XdndStatus"),
            intern(b"XdndLeave"),
            intern(b"XdndDrop"),
            intern(b"XdndFinished"),
            intern(b"XdndActionCopy"),
            intern(b"text/uri-list"),
        )
        else {
            return Err(crate::i18n::t("error.capture.drag_out_failed"));
        };

        let src = conn
            .generate_id()
            .map_err(|_| crate::i18n::t("error.capture.drag_out_failed"))?;
        conn.create_window(
            0,
            src,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &xproto::CreateWindowAux::new(),
        )
        .map_err(|_| crate::i18n::t("error.capture.drag_out_failed"))?;
        if conn
            .set_selection_owner(src, xdnd_selection, x11rb::CURRENT_TIME)
            .is_err()
        {
            let _ = conn.destroy_window(src);
            let _ = conn.flush();
            return Err(crate::i18n::t("error.capture.drag_out_failed"));
        }

        // 在活跃鼠标拖拽期间，winit 的 X11 连接通常已持有隐式被动指针抓取，
        // 独立连接 grab_pointer 会返回 AlreadyGrabbed；必须校验 GrabStatus::SUCCESS，
        // 失败时立即释放临时窗并优雅降级，绝不进入阻塞事件循环。
        let grab_ok = conn
            .grab_pointer(
                false,
                root,
                EventMask::POINTER_MOTION | EventMask::BUTTON_RELEASE,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                0u32,
                0u32,
                x11rb::CURRENT_TIME,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| reply.status == GrabStatus::SUCCESS);
        if !grab_ok {
            let _ = conn.destroy_window(src);
            let _ = conn.flush();
            log::warn!(
                "dnd drag_out x11 grab_pointer unavailable (already grabbed); degrading gracefully"
            );
            return Ok(DragOutOutcome::Unsupported);
        }

        let button1_held = || -> Option<bool> {
            let reply = conn.query_pointer(root).ok()?.reply().ok()?;
            Some(u16::from(reply.mask) & u16::from(KeyButMask::BUTTON1) != 0)
        };
        if button1_held() == Some(false) {
            let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
            let _ = conn.destroy_window(src);
            let _ = conn.flush();
            return Ok(DragOutOutcome::Completed { dropped: false });
        }

        let kb_grabbed = conn
            .grab_keyboard(
                false,
                root,
                x11rb::CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| reply.status == GrabStatus::SUCCESS);
        let escape_keycode = resolve_escape_keycode(&conn);
        let _ = conn.flush();

        let mut target: Option<u32> = None;
        let mut accepted = false;
        let mut dropped = false;
        let mut drop_sent_at: Option<Instant> = None;
        let started_at = Instant::now();
        let mut last_pointer_poll = started_at;

        let find_xdnd_target = |root_x: i16, root_y: i16| -> Option<u32> {
            let mut win = root;
            let mut chain = Vec::new();
            for _ in 0..16 {
                let reply = conn.query_pointer(win).ok()?.reply().ok()?;
                if reply.child == 0 || reply.child == src {
                    break;
                }
                win = reply.child;
                chain.push(win);
            }
            for candidate in chain.into_iter().rev() {
                if let Ok(cookie) =
                    conn.get_property(false, candidate, xdnd_aware, AtomEnum::ATOM, 0, 1)
                {
                    if let Ok(reply) = cookie.reply() {
                        if reply.value_len > 0 {
                            return Some(candidate);
                        }
                    }
                }
            }
            let _ = (root_x, root_y);
            None
        };

        let send_client = |dst: u32, msg_type: u32, data: [u32; 5]| {
            let ev = ClientMessageEvent {
                response_type: xproto::CLIENT_MESSAGE_EVENT,
                format: 32,
                sequence: 0,
                window: dst,
                type_: msg_type,
                data: ClientMessageData::from(data),
            };
            let _ = conn.send_event(false, dst, EventMask::NO_EVENT, ev);
            let _ = conn.flush();
        };

        let release_grabs = || {
            if kb_grabbed {
                let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
            }
            let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
            let _ = conn.flush();
        };

        loop {
            let now = Instant::now();
            let polled_button1 = if drop_sent_at.is_none()
                && now.saturating_duration_since(last_pointer_poll) >= X11_POINTER_POLL_INTERVAL
            {
                last_pointer_poll = now;
                button1_held()
            } else {
                Some(true)
            };
            match evaluate_x11_drag_tick(started_at, drop_sent_at, now, polled_button1, false) {
                X11DragTickDecision::FinishExit => break,
                X11DragTickDecision::CancelAndExit => {
                    release_grabs();
                    if let Some(curr) = target {
                        send_client(curr, xdnd_leave, [src, 0, 0, 0, 0]);
                    }
                    break;
                }
                X11DragTickDecision::ReleasePointer => {
                    release_grabs();
                    if let Some(curr) = target {
                        if accepted {
                            send_client(curr, xdnd_drop, [src, 0, x11rb::CURRENT_TIME, 0, 0]);
                            drop_sent_at = Some(now);
                            continue;
                        } else {
                            send_client(curr, xdnd_leave, [src, 0, 0, 0, 0]);
                        }
                    }
                    break;
                }
                X11DragTickDecision::Continue => {}
            }

            let event = match conn.poll_for_event() {
                Ok(Some(ev)) => ev,
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(8));
                    continue;
                }
                Err(_) => break,
            };
            match event {
                Event::MotionNotify(ev) if drop_sent_at.is_none() => {
                    let next_target = find_xdnd_target(ev.root_x, ev.root_y);
                    if next_target != target {
                        if let Some(prev) = target {
                            send_client(prev, xdnd_leave, [src, 0, 0, 0, 0]);
                        }
                        target = next_target;
                        accepted = false;
                        if let Some(curr) = target {
                            send_client(curr, xdnd_enter, [src, 5 << 24, uri_atom, 0, 0]);
                        }
                    }
                    if let Some(curr) = target {
                        let packed =
                            ((ev.root_x as u32 & 0xffff) << 16) | (ev.root_y as u32 & 0xffff);
                        send_client(
                            curr,
                            xdnd_position,
                            [src, 0, packed, ev.time, xdnd_action_copy],
                        );
                    }
                }
                Event::ClientMessage(ev) if ev.type_ == xdnd_status => {
                    let data = ev.data.as_data32();
                    accepted = (data[1] & 1) != 0;
                }
                Event::KeyPress(ev)
                    if drop_sent_at.is_none() && ev.detail == escape_keycode =>
                {
                    release_grabs();
                    if let Some(curr) = target {
                        send_client(curr, xdnd_leave, [src, 0, 0, 0, 0]);
                    }
                    break;
                }
                Event::ButtonRelease(ev) if drop_sent_at.is_none() => {
                    release_grabs();
                    if let Some(curr) = target {
                        if accepted {
                            send_client(curr, xdnd_drop, [src, 0, ev.time, 0, 0]);
                            drop_sent_at = Some(Instant::now());
                            continue;
                        } else {
                            send_client(curr, xdnd_leave, [src, 0, 0, 0, 0]);
                        }
                    }
                    break;
                }
                Event::SelectionRequest(req) if req.selection == xdnd_selection => {
                    let property = if req.property == 0 {
                        req.target
                    } else {
                        req.property
                    };
                    let served = if req.target == uri_atom {
                        conn.change_property8(
                            PropMode::REPLACE,
                            req.requestor,
                            property,
                            uri_atom,
                            uri_list.as_bytes(),
                        )
                        .is_ok()
                    } else {
                        false
                    };
                    if served {
                        dropped = true;
                    }
                    let notify = xproto::SelectionNotifyEvent {
                        response_type: xproto::SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: req.time,
                        requestor: req.requestor,
                        selection: req.selection,
                        target: req.target,
                        property: if served { property } else { 0 },
                    };
                    let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
                    let _ = conn.flush();
                }
                Event::ClientMessage(ev) if ev.type_ == xdnd_finished => {
                    dropped = true;
                    break;
                }
                _ => {}
            }
        }
        release_grabs();
        let _ = conn.destroy_window(src);
        let _ = conn.flush();
        Ok(DragOutOutcome::Completed { dropped })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_out_support_flag_matches_platform() {
        #[cfg(any(windows, target_os = "macos"))]
        assert!(is_supported());
    }

    #[test]
    fn x11_drag_tick_exits_on_button_release_escape_or_timeout() {
        let start = Instant::now();
        assert_eq!(
            evaluate_x11_drag_tick(start, None, start + Duration::from_millis(50), Some(true), false),
            X11DragTickDecision::Continue
        );
        // 指针轮询发现 Button1 已松开或查询失败时必须释放并退出，绝不永久阻塞。
        assert_eq!(
            evaluate_x11_drag_tick(start, None, start + Duration::from_millis(50), Some(false), false),
            X11DragTickDecision::ReleasePointer
        );
        assert_eq!(
            evaluate_x11_drag_tick(start, None, start + Duration::from_millis(50), None, false),
            X11DragTickDecision::ReleasePointer
        );
        // Esc 取消与总时长上限均立即中止拖拽。
        assert_eq!(
            evaluate_x11_drag_tick(start, None, start + Duration::from_millis(50), Some(true), true),
            X11DragTickDecision::CancelAndExit
        );
        assert_eq!(
            evaluate_x11_drag_tick(start, None, start + X11_MAX_DRAG_DURATION, Some(true), false),
            X11DragTickDecision::CancelAndExit
        );
        // 发送 XdndDrop 后超过完成超时则退出等待。
        let drop_at = start + Duration::from_secs(1);
        assert_eq!(
            evaluate_x11_drag_tick(start, Some(drop_at), drop_at + Duration::from_secs(1), Some(false), false),
            X11DragTickDecision::Continue
        );
        assert_eq!(
            evaluate_x11_drag_tick(start, Some(drop_at), drop_at + X11_DROP_FINISH_TIMEOUT, Some(false), false),
            X11DragTickDecision::FinishExit
        );
    }
}
