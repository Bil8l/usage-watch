use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::{Rc, Weak};
use std::sync::atomic::{fence, AtomicU32, Ordering};

use crate::json::Json;
use crate::win32::process::to_wide;

const S_OK: i32 = 0;
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;

const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
const KEY_READ: u32 = 0x0002_0019;
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;

const APP_ORIGIN: &str = "https://app.usagewatch.local/";
const APP_ORIGIN_FILTER: &str = "https://app.usagewatch.local/*";
const APP_ENTRY_URL: &str = "https://app.usagewatch.local/index.html";

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CoreWebView2Color {
    a: u8,
    r: u8,
    g: u8,
    b: u8,
}

const IID_IUNKNOWN: Guid = Guid {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

// 4E8A3389-C9D8-4BD2-B6B5-124FEE6CC14D
const IID_CREATE_ENV_COMPLETED: Guid = Guid {
    data1: 0x4E8A_3389,
    data2: 0xC9D8,
    data3: 0x4BD2,
    data4: [0xB6, 0xB5, 0x12, 0x4F, 0xEE, 0x6C, 0xC1, 0x4D],
};

// 6C4819F3-C9B7-4260-8127-C9F5BDE7F68C
const IID_CREATE_CONTROLLER_COMPLETED: Guid = Guid {
    data1: 0x6C48_19F3,
    data2: 0xC9B7,
    data3: 0x4260,
    data4: [0x81, 0x27, 0xC9, 0xF5, 0xBD, 0xE7, 0xF6, 0x8C],
};

// 57213F19-00E6-49FA-8E07-898EA01ECBD2
const IID_WEB_MESSAGE_RECEIVED: Guid = Guid {
    data1: 0x5721_3F19,
    data2: 0x00E6,
    data3: 0x49FA,
    data4: [0x8E, 0x07, 0x89, 0x8E, 0xA0, 0x1E, 0xCB, 0xD2],
};

// AB00B74C-15F1-4646-80E8-E76341D25D71
const IID_WEB_RESOURCE_REQUESTED: Guid = Guid {
    data1: 0xAB00_B74C,
    data2: 0x15F1,
    data3: 0x4646,
    data4: [0x80, 0xE8, 0xE7, 0x63, 0x41, 0xD2, 0x5D, 0x71],
};

// 9ADBE429-F36D-432B-9DDC-F8881FBD76E3
const IID_NAVIGATION_STARTING: Guid = Guid {
    data1: 0x9ADB_E429,
    data2: 0xF36D,
    data3: 0x432B,
    data4: [0x9D, 0xDC, 0xF8, 0x88, 0x1F, 0xBD, 0x76, 0xE3],
};

// D33A35BF-1C49-4F98-93AB-006E0533FE1C
const IID_NAVIGATION_COMPLETED: Guid = Guid {
    data1: 0xD33A_35BF,
    data2: 0x1C49,
    data3: 0x4F98,
    data4: [0x93, 0xAB, 0x00, 0x6E, 0x05, 0x33, 0xFE, 0x1C],
};

// D4C185FE-C81C-4989-97AF-2D3FA7AB5651
const IID_NEW_WINDOW_REQUESTED: Guid = Guid {
    data1: 0xD4C1_85FE,
    data2: 0xC81C,
    data3: 0x4989,
    data4: [0x97, 0xAF, 0x2D, 0x3F, 0xA7, 0xAB, 0x56, 0x51],
};

// 79E0AEA4-990B-42D9-AA1D-0FCC2E5BC7F1
const IID_PROCESS_FAILED: Guid = Guid {
    data1: 0x79E0_AEA4,
    data2: 0x990B,
    data3: 0x42D9,
    data4: [0xAA, 0x1D, 0x0F, 0xCC, 0x2E, 0x5B, 0xC7, 0xF1],
};

// C979903E-D4CA-4228-92EB-47EE3FA96EAB
const IID_CONTROLLER2: Guid = Guid {
    data1: 0xC979_903E,
    data2: 0xD4CA,
    data3: 0x4228,
    data4: [0x92, 0xEB, 0x47, 0xEE, 0x3F, 0xA9, 0x6E, 0xAB],
};

// FDB5AB74-AF33-4854-84F0-0A631DEB5EBA
const IID_SETTINGS3: Guid = Guid {
    data1: 0xFDB5_AB74,
    data2: 0xAF33,
    data3: 0x4854,
    data4: [0x84, 0xF0, 0x0A, 0x63, 0x1D, 0xEB, 0x5E, 0xBA],
};

// 183E7052-1D03-43A0-AB99-98E043B66B39
const IID_SETTINGS5: Guid = Guid {
    data1: 0x183E_7052,
    data2: 0x1D03,
    data3: 0x43A0,
    data4: [0xAB, 0x99, 0x98, 0xE0, 0x43, 0xB6, 0x6B, 0x39],
};

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lib_file_name: *const u16) -> isize;
    fn GetProcAddress(module: isize, proc_name: *const u8) -> *const c_void;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        hkey: isize,
        sub_key: *const u16,
        options: u32,
        sam_desired: u32,
        phk_result: *mut isize,
    ) -> i32;
    fn RegQueryValueExW(
        hkey: isize,
        value_name: *const u16,
        reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(pv: *mut c_void);
}

#[link(name = "shlwapi")]
extern "system" {
    fn SHCreateMemStream(p_init: *const u8, cb_init: u32) -> *mut c_void;
}

#[link(name = "user32")]
extern "system" {
    fn GetClientRect(hwnd: isize, lp_rect: *mut Rect) -> i32;
}

type CreateWebViewEnvFn = unsafe extern "system" fn(
    check_running_instance: i32,
    runtime_type: i32,
    user_data_folder: *const u16,
    environment_options: *mut c_void,
    handler: *mut c_void,
) -> i32;

// ---------------------------------------------------------------------------
// Raw COM vtable dispatch helpers
// ---------------------------------------------------------------------------

#[inline]
unsafe fn vtbl_slot(obj: *mut c_void, index: usize) -> *const c_void {
    let vtbl = *(obj as *const *const *const c_void);
    *vtbl.add(index)
}

unsafe fn com_query_interface(obj: *mut c_void, iid: &Guid) -> *mut c_void {
    if obj.is_null() {
        return null_mut();
    }
    type QiFn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
    let f: QiFn = std::mem::transmute(vtbl_slot(obj, 0));
    let mut out: *mut c_void = null_mut();
    let hr = f(obj, iid as *const Guid, &mut out);
    if hr >= 0 {
        out
    } else {
        null_mut()
    }
}

unsafe fn com_add_ref(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    type AddRefFn = unsafe extern "system" fn(*mut c_void) -> u32;
    let f: AddRefFn = std::mem::transmute(vtbl_slot(obj, 1));
    let _ = f(obj);
}

unsafe fn com_release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
    let f: ReleaseFn = std::mem::transmute(vtbl_slot(obj, 2));
    let _ = f(obj);
}

unsafe fn pwstr_to_string_and_free(ptr: *mut u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    let s = String::from_utf16_lossy(slice);
    CoTaskMemFree(ptr as *mut c_void);
    s
}

// ICoreWebView2Environment methods
// 3: CreateCoreWebView2Controller
// 4: CreateWebResourceResponse
unsafe fn env_create_controller(env: *mut c_void, hwnd: isize, handler: *mut c_void) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void, isize, *mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(env, 3));
    f(env, hwnd, handler)
}

unsafe fn env_create_web_resource_response(
    env: *mut c_void,
    stream: *mut c_void,
    status_code: i32,
    reason_phrase: *const u16,
    headers: *const u16,
) -> *mut c_void {
    type FnTy = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        i32,
        *const u16,
        *const u16,
        *mut *mut c_void,
    ) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(env, 4));
    let mut resp: *mut c_void = null_mut();
    let hr = f(env, stream, status_code, reason_phrase, headers, &mut resp);
    if hr >= 0 {
        resp
    } else {
        null_mut()
    }
}

// ICoreWebView2Controller methods
// 4: put_IsVisible
// 6: put_Bounds
// 23: NotifyParentWindowPositionChanged
// 24: Close
// 25: get_CoreWebView2
// ICoreWebView2Controller2: 27: put_DefaultBackgroundColor
unsafe fn controller_put_is_visible(ctrl: *mut c_void, visible: bool) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void, i32) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(ctrl, 4));
    f(ctrl, if visible { 1 } else { 0 })
}

unsafe fn controller_put_bounds(ctrl: *mut c_void, bounds: Rect) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void, Rect) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(ctrl, 6));
    f(ctrl, bounds)
}

unsafe fn controller_notify_parent_moved(ctrl: *mut c_void) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(ctrl, 23));
    f(ctrl)
}

unsafe fn controller_close(ctrl: *mut c_void) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(ctrl, 24));
    f(ctrl)
}

unsafe fn controller_get_webview(ctrl: *mut c_void) -> *mut c_void {
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(ctrl, 25));
    let mut wv: *mut c_void = null_mut();
    let hr = f(ctrl, &mut wv);
    if hr >= 0 {
        wv
    } else {
        null_mut()
    }
}

unsafe fn controller2_put_default_bg(ctrl: *mut c_void, color: CoreWebView2Color) {
    let ctrl2 = com_query_interface(ctrl, &IID_CONTROLLER2);
    if !ctrl2.is_null() {
        type FnTy = unsafe extern "system" fn(*mut c_void, CoreWebView2Color) -> i32;
        let f: FnTy = std::mem::transmute(vtbl_slot(ctrl2, 27));
        let _ = f(ctrl2, color);
        com_release(ctrl2);
    }
}

// ICoreWebView2 methods (IID 76eceacb-0462-4d94-ac83-423a6793775e):
// 3:  get_Settings
// 5:  Navigate
// 7:  add_NavigationStarting
// 15: add_NavigationCompleted
// 25: add_ProcessFailed
// 27: AddScriptToExecuteOnDocumentCreated
// 31: Reload
// 32: PostWebMessageAsJson
// 34: add_WebMessageReceived
// 44: add_NewWindowRequested
// 55: add_WebResourceRequested
// 57: AddWebResourceRequestedFilter
unsafe fn wv_get_settings(wv: *mut c_void) -> *mut c_void {
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(wv, 3));
    let mut settings: *mut c_void = null_mut();
    let hr = f(wv, &mut settings);
    if hr >= 0 {
        settings
    } else {
        null_mut()
    }
}

unsafe fn wv_navigate(wv: *mut c_void, uri: &str) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(wv, 5));
    let w = to_wide(uri);
    f(wv, w.as_ptr())
}

unsafe fn wv_add_event_handler(wv: *mut c_void, slot: usize, handler: *mut c_void) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(wv, slot));
    let mut token: i64 = 0;
    f(wv, handler, &mut token)
}

unsafe fn wv_add_script_on_doc_created(wv: *mut c_void, js: &str) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void, *const u16, *mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(wv, 27));
    let w = to_wide(js);
    f(wv, w.as_ptr(), null_mut())
}

unsafe fn wv_reload(wv: *mut c_void) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(wv, 31));
    f(wv)
}

unsafe fn wv_post_web_message_as_json(wv: *mut c_void, json_str: &str) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(wv, 32));
    let w = to_wide(json_str);
    f(wv, w.as_ptr())
}

unsafe fn wv_add_web_resource_requested_filter(
    wv: *mut c_void,
    uri: &str,
    resource_context: i32,
) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(wv, 57));
    let w = to_wide(uri);
    f(wv, w.as_ptr(), resource_context)
}

// ICoreWebView2Settings methods:
// 4:  put_IsScriptEnabled
// 6:  put_IsWebMessageEnabled
// 10: put_IsStatusBarEnabled
// 12: put_AreDevToolsEnabled
// 14: put_AreDefaultContextMenusEnabled
// 18: put_IsZoomControlEnabled
// 20: put_IsBuiltInErrorPageEnabled
// ICoreWebView2Settings3: 24: put_AreBrowserAcceleratorKeysEnabled
// ICoreWebView2Settings5: 30: put_IsPinchZoomEnabled
unsafe fn settings_put_bool(settings: *mut c_void, slot: usize, val: bool) {
    type FnTy = unsafe extern "system" fn(*mut c_void, i32) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(settings, slot));
    let _ = f(settings, if val { 1 } else { 0 });
}

unsafe fn configure_settings(wv: *mut c_void, devtools: bool) {
    let settings = wv_get_settings(wv);
    if settings.is_null() {
        return;
    }
    settings_put_bool(settings, 4, true); // IsScriptEnabled
    settings_put_bool(settings, 6, true); // IsWebMessageEnabled
    settings_put_bool(settings, 10, false); // IsStatusBarEnabled
    settings_put_bool(settings, 12, devtools); // AreDevToolsEnabled
    settings_put_bool(settings, 14, false); // AreDefaultContextMenusEnabled
    settings_put_bool(settings, 18, false); // IsZoomControlEnabled
    settings_put_bool(settings, 20, false); // IsBuiltInErrorPageEnabled

    let settings3 = com_query_interface(settings, &IID_SETTINGS3);
    if !settings3.is_null() {
        settings_put_bool(settings3, 24, false); // AreBrowserAcceleratorKeysEnabled
        com_release(settings3);
    }

    let settings5 = com_query_interface(settings, &IID_SETTINGS5);
    if !settings5.is_null() {
        settings_put_bool(settings5, 30, false); // IsPinchZoomEnabled
        com_release(settings5);
    }

    com_release(settings);
}

// EventArgs accessors
unsafe fn web_message_args_get_source(args: *mut c_void) -> Option<String> {
    if args.is_null() {
        return None;
    }
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(args, 3));
    let mut ptr: *mut u16 = null_mut();
    if f(args, &mut ptr) >= 0 && !ptr.is_null() {
        Some(pwstr_to_string_and_free(ptr))
    } else {
        None
    }
}

unsafe fn web_message_args_get_json(args: *mut c_void) -> Option<String> {
    if args.is_null() {
        return None;
    }
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(args, 4));
    let mut ptr: *mut u16 = null_mut();
    if f(args, &mut ptr) >= 0 && !ptr.is_null() {
        Some(pwstr_to_string_and_free(ptr))
    } else {
        None
    }
}

unsafe fn web_resource_args_get_request(args: *mut c_void) -> *mut c_void {
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(args, 3));
    let mut req: *mut c_void = null_mut();
    if f(args, &mut req) >= 0 {
        req
    } else {
        null_mut()
    }
}

unsafe fn web_resource_args_put_response(args: *mut c_void, resp: *mut c_void) -> i32 {
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(args, 5));
    f(args, resp)
}

unsafe fn web_resource_request_get_uri(req: *mut c_void) -> Option<String> {
    if req.is_null() {
        return None;
    }
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(req, 3));
    let mut ptr: *mut u16 = null_mut();
    if f(req, &mut ptr) >= 0 && !ptr.is_null() {
        Some(pwstr_to_string_and_free(ptr))
    } else {
        None
    }
}

unsafe fn nav_starting_args_get_uri(args: *mut c_void) -> Option<String> {
    if args.is_null() {
        return None;
    }
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(args, 3));
    let mut ptr: *mut u16 = null_mut();
    if f(args, &mut ptr) >= 0 && !ptr.is_null() {
        Some(pwstr_to_string_and_free(ptr))
    } else {
        None
    }
}

unsafe fn nav_starting_args_put_cancel(args: *mut c_void, cancel: bool) {
    if args.is_null() {
        return;
    }
    type FnTy = unsafe extern "system" fn(*mut c_void, i32) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(args, 8));
    let _ = f(args, if cancel { 1 } else { 0 });
}

unsafe fn new_window_args_put_handled(args: *mut c_void, handled: bool) {
    if args.is_null() {
        return;
    }
    type FnTy = unsafe extern "system" fn(*mut c_void, i32) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(args, 6));
    let _ = f(args, if handled { 1 } else { 0 });
}

unsafe fn process_failed_args_get_kind(args: *mut c_void) -> i32 {
    if args.is_null() {
        return 0;
    }
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut i32) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(args, 3));
    let mut kind: i32 = 0;
    let _ = f(args, &mut kind);
    kind
}

// ---------------------------------------------------------------------------
// Generic COM Callback Handler (1-arg Invoke(hr, ptr) or 2-arg Invoke(sender, args))
// ---------------------------------------------------------------------------

#[repr(C)]
struct ComHandlerVtbl<A, B> {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    invoke: unsafe extern "system" fn(*mut c_void, A, B) -> i32,
}

#[repr(C)]
struct ComHandler<A, B> {
    lp_vtbl: *const ComHandlerVtbl<A, B>,
    ref_count: AtomicU32,
    iid: Guid,
    callback: Box<dyn Fn(A, B) -> i32>,
}

impl<A: 'static, B: 'static> ComHandler<A, B> {
    fn new(iid: Guid, callback: impl Fn(A, B) -> i32 + 'static) -> *mut c_void {
        // Static vtable per monomorphized (A, B) pair.
        let vtbl = Box::leak(Box::new(ComHandlerVtbl::<A, B> {
            query_interface: Self::qi,
            add_ref: Self::add_ref,
            release: Self::release,
            invoke: Self::invoke,
        }));
        let obj = Box::new(Self {
            lp_vtbl: vtbl as *const ComHandlerVtbl<A, B>,
            ref_count: AtomicU32::new(1),
            iid,
            callback: Box::new(callback),
        });
        Box::into_raw(obj) as *mut c_void
    }

    unsafe extern "system" fn qi(
        this: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32 {
        if ppv.is_null() {
            return E_POINTER;
        }
        *ppv = null_mut();
        if this.is_null() || riid.is_null() {
            return E_NOINTERFACE;
        }
        let me = &*(this as *const Self);
        let req = *riid;
        if req == IID_IUNKNOWN || req == me.iid {
            me.ref_count.fetch_add(1, Ordering::Relaxed);
            *ppv = this;
            S_OK
        } else {
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        let me = &*(this as *const Self);
        me.ref_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let me = &*(this as *const Self);
        let prev = me.ref_count.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            fence(Ordering::Acquire);
            drop(Box::from_raw(this as *mut Self));
        }
        prev.saturating_sub(1)
    }

    unsafe extern "system" fn invoke(this: *mut c_void, a: A, b: B) -> i32 {
        let me = &*(this as *const Self);
        (me.callback)(a, b)
    }
}

// ---------------------------------------------------------------------------
// Locate EmbeddedBrowserWebView.dll (WebView2 Runtime -> Edge channels -> disk fallback)
// ---------------------------------------------------------------------------

fn read_reg_string(root: isize, subkey: &str, value_name: &str) -> Option<String> {
    let sub_w = to_wide(subkey);
    let val_w = to_wide(value_name);
    let mut hkey: isize = 0;
    let rc = unsafe { RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) };
    if rc != 0 || hkey == 0 {
        return None;
    }

    let mut ty: u32 = 0;
    let mut byte_len: u32 = 0;
    let rc2 = unsafe {
        RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            null_mut(),
            &mut ty,
            null_mut(),
            &mut byte_len,
        )
    };
    if rc2 != 0 || byte_len == 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
        unsafe { RegCloseKey(hkey) };
        return None;
    }

    let mut buf = vec![0u16; (byte_len as usize + 1) / 2];
    let mut actual_len = (buf.len() * 2) as u32;
    let rc3 = unsafe {
        RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            null_mut(),
            &mut ty,
            buf.as_mut_ptr() as *mut u8,
            &mut actual_len,
        )
    };
    unsafe { RegCloseKey(hkey) };
    if rc3 != 0 {
        return None;
    }

    let unit_len = (actual_len as usize) / 2;
    let slice = &buf[..unit_len.min(buf.len())];
    let trimmed = match slice.iter().position(|&u| u == 0) {
        Some(pos) => &slice[..pos],
        None => slice,
    };
    let s = String::from_utf16_lossy(trimmed).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn dll_from_version_dir(dir: &Path) -> Option<PathBuf> {
    let candidate = dir
        .join("EBWebView")
        .join("x64")
        .join("EmbeddedBrowserWebView.dll");
    if candidate.is_file() {
        return Some(candidate);
    }
    if dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("EmbeddedBrowserWebView.dll"))
        .unwrap_or(false)
        && dir.is_file()
    {
        return Some(dir.to_path_buf());
    }
    None
}

fn parse_version_tuple(name: &str) -> Option<[u64; 4]> {
    let mut parts = [0u64; 4];
    let mut count = 0usize;
    for seg in name.split('.') {
        if count >= 4 {
            return None;
        }
        parts[count] = seg.parse::<u64>().ok()?;
        count += 1;
    }
    if count >= 2 {
        Some(parts)
    } else {
        None
    }
}

fn scan_application_dir(app_dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(app_dir).ok()?;
    let mut best: Option<([u64; 4], PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if let Some(ver) = parse_version_tuple(name) {
                if best.as_ref().map_or(true, |(b_ver, _)| ver > *b_ver) {
                    if let Some(dll) = dll_from_version_dir(&path) {
                        best = Some((ver, dll));
                    }
                }
            }
        }
    }
    best.map(|(_, dll)| dll)
}

fn find_embedded_webview_dll() -> Option<(PathBuf, i32)> {
    // (GUID, runtime_type: 0 = Evergreen WebView2 Runtime, 1 = Edge Channel)
    const CLIENTS: [(&str, i32); 4] = [
        ("{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}", 0), // WebView2 Runtime
        ("{56EB18F8-B008-4CBD-B6D2-8C97FE7E9062}", 1), // Edge Stable
        ("{2CD8A007-E189-409D-A2C8-9AF4EF3C72AA}", 1), // Edge Beta
        ("{0D50BFEC-CD6A-4F9A-964C-C7416E3ACB10}", 1), // Edge Dev
    ];

    const ROOTS: [(isize, &str); 3] = [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\EdgeUpdate"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\EdgeUpdate"),
    ];

    for &(guid, runtime_type) in &CLIENTS {
        for &(root, base) in &ROOTS {
            // 1. Check ClientState\<GUID> -> EBWebView
            let cs_key = format!(r"{}\ClientState\{}", base, guid);
            if let Some(eb) = read_reg_string(root, &cs_key, "EBWebView") {
                if let Some(dll) = dll_from_version_dir(Path::new(&eb)) {
                    return Some((dll, runtime_type));
                }
            }

            // 2. Check Clients\<GUID> -> location + pv
            let c_key = format!(r"{}\Clients\{}", base, guid);
            if let (Some(loc), Some(pv)) = (
                read_reg_string(root, &c_key, "location"),
                read_reg_string(root, &c_key, "pv"),
            ) {
                let ver_dir = PathBuf::from(&loc).join(&pv);
                if let Some(dll) = dll_from_version_dir(&ver_dir) {
                    return Some((dll, runtime_type));
                }
                if let Some(dll) = scan_application_dir(Path::new(&loc)) {
                    return Some((dll, runtime_type));
                }
            }
        }
    }

    // 3. Disk fallbacks in Program Files / LocalAppData
    let mut fallback_roots: Vec<(PathBuf, i32)> = Vec::new();
    for env_var in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Ok(base) = std::env::var(env_var) {
            if !base.is_empty() {
                fallback_roots.push((
                    PathBuf::from(&base)
                        .join("Microsoft")
                        .join("EdgeWebView")
                        .join("Application"),
                    0,
                ));
            }
        }
    }
    for env_var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Ok(base) = std::env::var(env_var) {
            if !base.is_empty() {
                fallback_roots.push((
                    PathBuf::from(&base)
                        .join("Microsoft")
                        .join("Edge")
                        .join("Application"),
                    1,
                ));
            }
        }
    }

    for (dir, runtime_type) in fallback_roots {
        if let Some(dll) = scan_application_dir(&dir) {
            return Some((dll, runtime_type));
        }
    }

    None
}

fn webview_user_data_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::utils::home_dir().join("AppData").join("Local"));
    let dir = base.join("UsageWatch").join("WebView2");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn parse_bg_color(hex: &str) -> CoreWebView2Color {
    let clean = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if clean.len() >= 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&clean[0..2], 16),
            u8::from_str_radix(&clean[2..4], 16),
            u8::from_str_radix(&clean[4..6], 16),
        ) {
            return CoreWebView2Color { a: 255, r, g, b };
        }
    }
    CoreWebView2Color {
        a: 255,
        r: 0x0E,
        g: 0x10,
        b: 0x14,
    }
}

// ---------------------------------------------------------------------------
// Preload JS bridge (exact 23 methods from src/main/preload.js + native drag/resize)
// ---------------------------------------------------------------------------

const PRELOAD_SCRIPT: &str = r#"(function () {
  if (window.__usageWatchBridgeInstalled) return;
  window.__usageWatchBridgeInstalled = true;

  const wv = window.chrome && window.chrome.webview;
  let nextId = 1;
  const pending = new Map();
  const listeners = new Map();

  function post(msg) {
    if (wv) wv.postMessage(msg);
  }

  function invoke(channel, args) {
    return new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      post({ type: 'invoke', id, channel, args: args === undefined ? null : args });
    });
  }

  function subscribe(channel, cb) {
    if (typeof cb !== 'function') return function () {};
    let set = listeners.get(channel);
    if (!set) {
      set = new Set();
      listeners.set(channel, set);
    }
    set.add(cb);
    return function () {
      const cur = listeners.get(channel);
      if (cur) cur.delete(cb);
    };
  }

  if (wv) {
    wv.addEventListener('message', function (event) {
      const msg = event && event.data;
      if (!msg || typeof msg !== 'object') return;
      if (msg.type === 'response') {
        const entry = pending.get(msg.id);
        if (entry) {
          pending.delete(msg.id);
          if (msg.ok === false || (msg.error !== undefined && msg.error !== null)) {
            entry.reject(new Error(String(msg.error || 'IPC error')));
          } else {
            entry.resolve(msg.result);
          }
        }
      } else if (msg.type === 'event') {
        const set = listeners.get(msg.channel);
        if (set) {
          for (const cb of Array.from(set)) {
            try { cb(msg.data); } catch (_) {}
          }
        }
      }
    });
  }

  Object.defineProperty(window, 'usageWatch', {
    value: Object.freeze({
      platform: 'win32',
      getState: () => invoke('app:get-state'),
      refresh: (force = true) => invoke('quota:refresh', { force }),
      discoverAcp: (force = true) => invoke('acp:discover', { force }),
      probeAcpAgent: (agentId) => invoke('acp:probe-agent', agentId),
      claimReset: (providerId, creditId, accountKey = null) =>
        invoke('quota:claim-reset', { providerId, creditId, accountKey }),
      dismissAccount: (providerType, accountKey) =>
        invoke('account:dismiss', { providerType, accountKey }),
      restoreAccount: (providerType, accountKey) =>
        invoke('account:restore', { providerType, accountKey }),
      renameAccount: (providerType, accountKey, alias) =>
        invoke('account:rename', { providerType, accountKey, alias }),
      openExternal: (url) => invoke('shell:open-external', url),
      updateConfig: (patch) => invoke('config:update', patch),
      togglePin: () => invoke('window:toggle-pin'),
      hideToTray: () => invoke('window:hide'),
      snapCorner: (corner) => invoke('window:snap-corner', corner),
      fitHeight: (height, opts) => invoke('window:fit-height', Object.assign({ height }, opts || {})),
      onQuotaUpdate: (cb) => subscribe('quota:update', cb),
      onConfigUpdate: (cb) => subscribe('config:updated', cb),
      onAcpUpdate: (cb) => subscribe('acp:updated', cb),
      onLoadingState: (cb) => subscribe('quota:loading', cb),
      onActivityUpdate: (cb) => subscribe('activity:update', cb),
      checkForUpdates: () => invoke('updater:check'),
      applyUpdate: () => invoke('updater:apply'),
      cancelUpdate: () => invoke('updater:cancel'),
      onUpdaterState: (cb) => subscribe('updater:state', cb)
    }),
    writable: false,
    configurable: false
  });

  // Frameless window drag-on-move (.topbar-drag) + 6px edge resize hitzones
  const EDGE = 6;
  const CURSORS = {
    n: 'ns-resize',
    s: 'ns-resize',
    e: 'ew-resize',
    w: 'ew-resize',
    ne: 'nesw-resize',
    sw: 'nesw-resize',
    nw: 'nwse-resize',
    se: 'nwse-resize'
  };

  function detectEdge(clientX, clientY) {
    const w = window.innerWidth;
    const h = window.innerHeight;
    const top = clientY <= EDGE;
    const bottom = clientY >= h - EDGE;
    const left = clientX <= EDGE;
    const right = clientX >= w - EDGE;
    if (top && left) return 'nw';
    if (top && right) return 'ne';
    if (bottom && left) return 'sw';
    if (bottom && right) return 'se';
    if (top) return 'n';
    if (bottom) return 's';
    if (left) return 'w';
    if (right) return 'e';
    return '';
  }

  let dragArmed = null;
  let lastEdgeCursor = '';

  function setEdgeCursor(cur) {
    if (cur === lastEdgeCursor) return;
    lastEdgeCursor = cur;
    if (document.documentElement) {
      document.documentElement.style.cursor = cur;
    }
  }

  document.addEventListener('mousedown', function (e) {
    if (e.button !== 0) return;

    const edge = detectEdge(e.clientX, e.clientY);
    if (edge) {
      dragArmed = null;
      e.preventDefault();
      e.stopPropagation();
      post({ type: 'native', action: 'start-resize', edge });
      return;
    }

    const target = e.target;
    if (
      e.detail === 1 &&
      target &&
      typeof target.closest === 'function' &&
      target.closest('.topbar-drag') &&
      !target.closest('button, a, input, select, textarea, [role="button"], .no-drag')
    ) {
      dragArmed = { x: e.screenX, y: e.screenY };
    } else {
      dragArmed = null;
    }
  }, true);

  window.addEventListener('mousemove', function (e) {
    if (dragArmed) {
      if ((e.buttons & 1) === 0) {
        dragArmed = null;
      } else if (Math.hypot(e.screenX - dragArmed.x, e.screenY - dragArmed.y) > 3) {
        dragArmed = null;
        post({ type: 'native', action: 'start-drag' });
        return;
      }
    }

    if ((e.buttons & 1) === 0) {
      const edge = detectEdge(e.clientX, e.clientY);
      setEdgeCursor(edge ? CURSORS[edge] : '');
    } else if (lastEdgeCursor) {
      setEdgeCursor('');
    }
  }, true);

  window.addEventListener('mouseup', function () {
    dragArmed = null;
  }, true);

  window.addEventListener('blur', function () {
    dragArmed = null;
    setEdgeCursor('');
  });

  document.addEventListener('mouseleave', function () {
    setEdgeCursor('');
  });
})();
"#;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

pub enum WebViewEvent {
    Ready,
    Invoke {
        id: u64,
        channel: String,
        args: Json,
    },
    StartDrag,
    StartResize(String),
    ProcessFailed(i32),
}

pub struct WebViewHost {
    hwnd: isize,
    devtools: bool,
    on_event: Rc<dyn Fn(WebViewEvent)>,
    env: Cell<*mut c_void>,
    controller: Cell<*mut c_void>,
    webview: Cell<*mut c_void>,
    pending_bounds: Cell<(i32, i32)>,
    pending_visible: Cell<bool>,
    pending_bg_hex: RefCell<String>,
    pending_messages: RefCell<Vec<String>>,
    ready_fired: Cell<bool>,
    closed: Cell<bool>,
}

impl WebViewHost {
    pub fn create(
        hwnd: isize,
        bg_hex: &str,
        devtools: bool,
        on_event: Box<dyn Fn(WebViewEvent)>,
    ) -> Result<Rc<RefCell<WebViewHost>>, String> {
        let (dll_path, runtime_type) = find_embedded_webview_dll().ok_or_else(|| {
            "Microsoft Edge WebView2 Runtime not found. Please install Edge WebView2 Runtime."
                .to_string()
        })?;

        let dll_wide = to_wide(&dll_path.to_string_lossy());
        let hmod = unsafe { LoadLibraryW(dll_wide.as_ptr()) };
        if hmod == 0 {
            return Err(format!(
                "Failed to load EmbeddedBrowserWebView.dll from {}",
                dll_path.display()
            ));
        }

        let proc_ptr = unsafe {
            GetProcAddress(
                hmod,
                b"CreateWebViewEnvironmentWithOptionsInternal\0".as_ptr(),
            )
        };
        if proc_ptr.is_null() {
            return Err(
                "CreateWebViewEnvironmentWithOptionsInternal export not found in WebView2 DLL"
                    .to_string(),
            );
        }
        let create_env: CreateWebViewEnvFn = unsafe { std::mem::transmute(proc_ptr) };

        let mut rc_client = Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            GetClientRect(hwnd, &mut rc_client);
        }
        let init_w = (rc_client.right - rc_client.left).max(1);
        let init_h = (rc_client.bottom - rc_client.top).max(1);

        let host = Rc::new(RefCell::new(WebViewHost {
            hwnd,
            devtools,
            on_event: Rc::from(on_event),
            env: Cell::new(null_mut()),
            controller: Cell::new(null_mut()),
            webview: Cell::new(null_mut()),
            pending_bounds: Cell::new((init_w, init_h)),
            pending_visible: Cell::new(true),
            pending_bg_hex: RefCell::new(bg_hex.to_string()),
            pending_messages: RefCell::new(Vec::new()),
            ready_fired: Cell::new(false),
            closed: Cell::new(false),
        }));

        let weak_host = Rc::downgrade(&host);
        let env_handler = ComHandler::<i32, *mut c_void>::new(
            IID_CREATE_ENV_COMPLETED,
            move |hr, env_ptr| {
                on_environment_created(&weak_host, hr, env_ptr);
                S_OK
            },
        );

        let user_data_dir = webview_user_data_dir();
        let user_data_wide = to_wide(&user_data_dir.to_string_lossy());
        let hr = unsafe {
            create_env(
                1,
                runtime_type,
                user_data_wide.as_ptr(),
                null_mut(),
                env_handler,
            )
        };
        unsafe {
            com_release(env_handler);
        }

        if hr < 0 {
            return Err(format!(
                "CreateWebViewEnvironmentWithOptionsInternal failed (HRESULT 0x{:08X})",
                hr as u32
            ));
        }

        Ok(host)
    }

    pub fn set_bounds(&self, width: i32, height: i32) {
        let w = width.max(0);
        let h = height.max(0);
        self.pending_bounds.set((w, h));
        let ctrl = self.controller.get();
        if !ctrl.is_null() && !self.closed.get() {
            unsafe {
                controller_put_bounds(
                    ctrl,
                    Rect {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    },
                );
            }
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.pending_visible.set(visible);
        let ctrl = self.controller.get();
        if !ctrl.is_null() && !self.closed.get() {
            unsafe {
                controller_put_is_visible(ctrl, visible);
            }
        }
    }

    pub fn set_background_color(&self, hex: &str) {
        *self.pending_bg_hex.borrow_mut() = hex.to_string();
        let ctrl = self.controller.get();
        if !ctrl.is_null() && !self.closed.get() {
            unsafe {
                controller2_put_default_bg(ctrl, parse_bg_color(hex));
            }
        }
    }

    pub fn notify_parent_window_position_changed(&self) {
        let ctrl = self.controller.get();
        if !ctrl.is_null() && !self.closed.get() {
            unsafe {
                controller_notify_parent_moved(ctrl);
            }
        }
    }

    pub fn post_json(&self, json: &Json) {
        if self.closed.get() {
            return;
        }
        let serialized = json.to_string_compact();
        let wv = self.webview.get();
        if !wv.is_null() {
            unsafe {
                wv_post_web_message_as_json(wv, &serialized);
            }
        } else {
            self.pending_messages.borrow_mut().push(serialized);
        }
    }

    pub fn reload(&self) {
        if self.closed.get() {
            return;
        }
        let wv = self.webview.get();
        if !wv.is_null() {
            unsafe {
                wv_reload(wv);
            }
        }
    }

    pub fn close(&mut self) {
        self.close_inner();
    }

    fn close_inner(&self) {
        if self.closed.replace(true) {
            return;
        }
        let wv = self.webview.replace(null_mut());
        let ctrl = self.controller.replace(null_mut());
        let env = self.env.replace(null_mut());

        unsafe {
            if !ctrl.is_null() {
                controller_close(ctrl);
            }
            if !wv.is_null() {
                com_release(wv);
            }
            if !ctrl.is_null() {
                com_release(ctrl);
            }
            if !env.is_null() {
                com_release(env);
            }
        }
    }
}

impl Drop for WebViewHost {
    fn drop(&mut self) {
        self.close_inner();
    }
}

// ---------------------------------------------------------------------------
// Async WebView2 lifecycle callbacks
// ---------------------------------------------------------------------------

fn on_environment_created(weak_host: &Weak<RefCell<WebViewHost>>, hr: i32, env_ptr: *mut c_void) {
    if hr < 0 || env_ptr.is_null() {
        return;
    }
    let Some(host_rc) = weak_host.upgrade() else {
        return;
    };

    let hwnd = {
        let host = host_rc.borrow();
        if host.closed.get() {
            return;
        }
        unsafe {
            com_add_ref(env_ptr);
        }
        host.env.set(env_ptr);
        host.hwnd
    };

    let weak_for_ctrl = Rc::downgrade(&host_rc);
    let ctrl_handler = ComHandler::<i32, *mut c_void>::new(
        IID_CREATE_CONTROLLER_COMPLETED,
        move |ctrl_hr, ctrl_ptr| {
            on_controller_created(&weak_for_ctrl, ctrl_hr, ctrl_ptr);
            S_OK
        },
    );

    unsafe {
        let _ = env_create_controller(env_ptr, hwnd, ctrl_handler);
        com_release(ctrl_handler);
    }
}

fn on_controller_created(
    weak_host: &Weak<RefCell<WebViewHost>>,
    hr: i32,
    ctrl_ptr: *mut c_void,
) {
    if hr < 0 || ctrl_ptr.is_null() {
        return;
    }
    let Some(host_rc) = weak_host.upgrade() else {
        return;
    };

    let (wv_ptr, env_ptr, devtools, bg_hex, bounds, visible, queued_msgs, on_event) = {
        let host = host_rc.borrow();
        if host.closed.get() {
            unsafe {
                controller_close(ctrl_ptr);
            }
            return;
        }
        let wv = unsafe { controller_get_webview(ctrl_ptr) };
        if wv.is_null() {
            return;
        }
        unsafe {
            com_add_ref(ctrl_ptr);
        }
        host.controller.set(ctrl_ptr);
        host.webview.set(wv);

        let msgs = std::mem::take(&mut *host.pending_messages.borrow_mut());
        let bg = host.pending_bg_hex.borrow().clone();
        (
            wv,
            host.env.get(),
            host.devtools,
            bg,
            host.pending_bounds.get(),
            host.pending_visible.get(),
            msgs,
            Rc::clone(&host.on_event),
        )
    };

    unsafe {
        // Controller configuration (keep AllowExternalDrop enabled so WebView2 OLE IDropTarget
        // handles intra-page HTML5 drag-and-drop; NavigationStarting still blocks external URLs)
        controller2_put_default_bg(ctrl_ptr, parse_bg_color(&bg_hex));
        controller_put_bounds(
            ctrl_ptr,
            Rect {
                left: 0,
                top: 0,
                right: bounds.0,
                bottom: bounds.1,
            },
        );
        controller_put_is_visible(ctrl_ptr, visible);

        // Settings hardening
        configure_settings(wv_ptr, devtools);

        // 1. WebResourceRequested filter + handler for embedded assets
        let _ = wv_add_web_resource_requested_filter(wv_ptr, APP_ORIGIN_FILTER, 0);
        let weak_res = Rc::downgrade(&host_rc);
        let res_handler = ComHandler::<*mut c_void, *mut c_void>::new(
            IID_WEB_RESOURCE_REQUESTED,
            move |_sender, args| {
                handle_web_resource_requested(&weak_res, env_ptr, args);
                S_OK
            },
        );
        let _ = wv_add_event_handler(wv_ptr, 55, res_handler);
        com_release(res_handler);

        // 2. NavigationStarting: allow ONLY https://app.usagewatch.local/*
        let nav_start_handler = ComHandler::<*mut c_void, *mut c_void>::new(
            IID_NAVIGATION_STARTING,
            move |_sender, args| {
                if let Some(uri) = nav_starting_args_get_uri(args) {
                    if !uri.starts_with(APP_ORIGIN) {
                        nav_starting_args_put_cancel(args, true);
                    }
                }
                S_OK
            },
        );
        let _ = wv_add_event_handler(wv_ptr, 7, nav_start_handler);
        com_release(nav_start_handler);

        // 3. NewWindowRequested: block all popups
        let new_win_handler = ComHandler::<*mut c_void, *mut c_void>::new(
            IID_NEW_WINDOW_REQUESTED,
            move |_sender, args| {
                new_window_args_put_handled(args, true);
                S_OK
            },
        );
        let _ = wv_add_event_handler(wv_ptr, 44, new_win_handler);
        com_release(new_win_handler);

        // 4. ProcessFailed
        let on_event_pf = Rc::clone(&on_event);
        let pf_handler = ComHandler::<*mut c_void, *mut c_void>::new(
            IID_PROCESS_FAILED,
            move |_sender, args| {
                let kind = process_failed_args_get_kind(args);
                (on_event_pf)(WebViewEvent::ProcessFailed(kind));
                S_OK
            },
        );
        let _ = wv_add_event_handler(wv_ptr, 25, pf_handler);
        com_release(pf_handler);

        // 5. WebMessageReceived (enforce APP_ORIGIN source isolation)
        let on_event_msg = Rc::clone(&on_event);
        let msg_handler = ComHandler::<*mut c_void, *mut c_void>::new(
            IID_WEB_MESSAGE_RECEIVED,
            move |_sender, args| {
                let valid_origin = web_message_args_get_source(args)
                    .map(|src| src.starts_with(APP_ORIGIN))
                    .unwrap_or(false);
                if valid_origin {
                    if let Some(raw) = web_message_args_get_json(args) {
                        dispatch_web_message(&on_event_msg, &raw);
                    }
                }
                S_OK
            },
        );
        let _ = wv_add_event_handler(wv_ptr, 34, msg_handler);
        com_release(msg_handler);

        // 6. NavigationCompleted -> emit Ready once on initial document load
        let weak_ready = Rc::downgrade(&host_rc);
        let on_event_ready = Rc::clone(&on_event);
        let nav_done_handler = ComHandler::<*mut c_void, *mut c_void>::new(
            IID_NAVIGATION_COMPLETED,
            move |_sender, _args| {
                let should_fire = weak_ready
                    .upgrade()
                    .map(|h| {
                        let b = h.borrow();
                        !b.closed.get() && !b.ready_fired.replace(true)
                    })
                    .unwrap_or(false);
                if should_fire {
                    (on_event_ready)(WebViewEvent::Ready);
                }
                S_OK
            },
        );
        let _ = wv_add_event_handler(wv_ptr, 15, nav_done_handler);
        com_release(nav_done_handler);

        // 7. Inject preload script BEFORE navigating to index.html
        let _ = wv_add_script_on_doc_created(wv_ptr, PRELOAD_SCRIPT);

        // 8. Navigate to embedded app entry point
        let _ = wv_navigate(wv_ptr, APP_ENTRY_URL);

        // 9. Flush any messages queued before controller initialization completed
        for msg in queued_msgs {
            let _ = wv_post_web_message_as_json(wv_ptr, &msg);
        }
    }
}

unsafe fn handle_web_resource_requested(
    weak_host: &Weak<RefCell<WebViewHost>>,
    env_ptr: *mut c_void,
    args: *mut c_void,
) {
    if args.is_null() || env_ptr.is_null() {
        return;
    }
    let alive = weak_host
        .upgrade()
        .map(|h| !h.borrow().closed.get())
        .unwrap_or(false);
    if !alive {
        return;
    }

    let req = web_resource_args_get_request(args);
    if req.is_null() {
        return;
    }
    let uri = web_resource_request_get_uri(req);
    com_release(req);

    let Some(uri) = uri else {
        return;
    };
    let Some(rel_path) = uri.strip_prefix(APP_ORIGIN) else {
        return;
    };

    if let Some((mime, bytes)) = crate::assets::get_asset(rel_path) {
        let stream = SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32);
        let reason = to_wide("OK");
        let headers = to_wide(&format!(
            "Content-Type: {}\r\nCache-Control: no-cache\r\n",
            mime
        ));
        let resp = env_create_web_resource_response(
            env_ptr,
            stream,
            200,
            reason.as_ptr(),
            headers.as_ptr(),
        );
        if !stream.is_null() {
            com_release(stream);
        }
        if !resp.is_null() {
            let _ = web_resource_args_put_response(args, resp);
            com_release(resp);
        }
    } else {
        let reason = to_wide("Not Found");
        let headers = to_wide("Content-Type: text/plain; charset=utf-8\r\n");
        let resp = env_create_web_resource_response(
            env_ptr,
            null_mut(),
            404,
            reason.as_ptr(),
            headers.as_ptr(),
        );
        if !resp.is_null() {
            let _ = web_resource_args_put_response(args, resp);
            com_release(resp);
        }
    }
}

fn dispatch_web_message(on_event: &Rc<dyn Fn(WebViewEvent)>, raw: &str) {
    let Ok(val) = Json::parse(raw) else {
        return;
    };
    let Some(msg_type) = val.get_str("type") else {
        return;
    };
    match msg_type {
        "invoke" => {
            let id = val.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let Some(channel) = val.get_str("channel") else {
                return;
            };
            let args = val.get("args").cloned().unwrap_or(Json::Null);
            (on_event)(WebViewEvent::Invoke {
                id,
                channel: channel.to_string(),
                args,
            });
        }
        "native" => match val.get_str("action") {
            Some("start-drag") => (on_event)(WebViewEvent::StartDrag),
            Some("start-resize") => {
                if let Some(edge) = val.get_str("edge") {
                    (on_event)(WebViewEvent::StartResize(edge.to_string()));
                }
            }
            _ => {}
        },
        _ => {}
    }
}
