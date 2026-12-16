use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::{Rc, Weak};
use std::sync::atomic::{fence, AtomicU32, Ordering};
use std::sync::OnceLock;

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

// CB56846C-4168-4D53-B04F-03B6D6796FF2 (ICoreWebView2Settings4)
const IID_SETTINGS4: Guid = Guid {
    data1: 0xCB56_846C,
    data2: 0x4168,
    data3: 0x4D53,
    data4: [0xB0, 0x4F, 0x03, 0xB6, 0xD6, 0x79, 0x6F, 0xF2],
};

// 11CB3ACD-9BC8-43B8-83BF-F40753714F87 (ICoreWebView2Settings6)
const IID_SETTINGS6: Guid = Guid {
    data1: 0x11CB_3ACD,
    data2: 0x9BC8,
    data3: 0x43B8,
    data4: [0x83, 0xBF, 0xF4, 0x07, 0x53, 0x71, 0x4F, 0x87],
};

// 9E6B0E8F-86AD-4E81-8147-A9B5EDB68650 (ICoreWebView2Settings8)
const IID_SETTINGS8: Guid = Guid {
    data1: 0x9E6B_0E8F,
    data2: 0x86AD,
    data3: 0x4E81,
    data4: [0x81, 0x47, 0xA9, 0xB5, 0xED, 0xB6, 0x86, 0x50],
};

// 2FDE08A8-1E9A-4766-8C05-95A9CEB9D1C5 (ICoreWebView2EnvironmentOptions)
const IID_ENVIRONMENT_OPTIONS: Guid = Guid {
    data1: 0x2FDE_08A8,
    data2: 0x1E9A,
    data3: 0x4766,
    data4: [0x8C, 0x05, 0x95, 0xA9, 0xCE, 0xB9, 0xD1, 0xC5],
};

// A0D6DF20-3B92-416D-AA0C-437A9C727857 (ICoreWebView2_3)
const IID_WEBVIEW2_3: Guid = Guid {
    data1: 0xA0D6_DF20,
    data2: 0x3B92,
    data3: 0x416D,
    data4: [0xAA, 0x0C, 0x43, 0x7A, 0x9C, 0x72, 0x78, 0x57],
};

// 00F206A7-9D17-4605-91F6-4E8E4DE192E3 (ICoreWebView2TrySuspendCompletedHandler)
const IID_TRY_SUSPEND_COMPLETED: Guid = Guid {
    data1: 0x00F2_06A7,
    data2: 0x9D17,
    data3: 0x4605,
    data4: [0x91, 0xF6, 0x4E, 0x8E, 0x4D, 0xE1, 0x92, 0xE3],
};

// 6921F954-79B0-437F-A997-C85811897C68 (ICoreWebView2_19)
const IID_WEBVIEW2_19: Guid = Guid {
    data1: 0x6921_F954,
    data2: 0x79B0,
    data3: 0x437F,
    data4: [0xA9, 0x97, 0xC8, 0x58, 0x11, 0x89, 0x7C, 0x68],
};

const COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW: i32 = 1;

const WEBVIEW2_BROWSER_ARGS: &str = "\
--disable-gpu \
--renderer-process-limit=1 \
--js-flags=--max-old-space-size=32 \
--disk-cache-size=1 \
--media-cache-size=1 \
--disable-extensions \
--disable-background-networking \
--disable-component-update \
--disable-sync \
--disable-translate \
--disable-spell-checking \
--disable-features=msSmartScreenProtection,Translate,BackForwardCache,MediaRouter,OptimizationHints,AutofillServerCommunication,PaintHolding";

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
    fn CoTaskMemAlloc(cb: usize) -> *mut c_void;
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

unsafe fn alloc_co_task_wide(s: &str) -> *mut u16 {
    let w = to_wide(s);
    let byte_len = w.len() * std::mem::size_of::<u16>();
    let mem = CoTaskMemAlloc(byte_len) as *mut u16;
    if !mem.is_null() {
        std::ptr::copy_nonoverlapping(w.as_ptr(), mem, w.len());
    }
    mem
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

// ICoreWebView2_3 methods:
// 68: TrySuspend
// 69: Resume
unsafe fn wv3_try_suspend(wv: *mut c_void, handler: *mut c_void) -> i32 {
    let wv3 = com_query_interface(wv, &IID_WEBVIEW2_3);
    if wv3.is_null() {
        return E_NOINTERFACE;
    }
    type FnTy = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(wv3, 68));
    let hr = f(wv3, handler);
    com_release(wv3);
    hr
}

unsafe fn wv3_resume(wv: *mut c_void) -> i32 {
    let wv3 = com_query_interface(wv, &IID_WEBVIEW2_3);
    if wv3.is_null() {
        return E_NOINTERFACE;
    }
    type FnTy = unsafe extern "system" fn(*mut c_void) -> i32;
    let f: FnTy = std::mem::transmute(vtbl_slot(wv3, 69));
    let hr = f(wv3);
    com_release(wv3);
    hr
}

// ICoreWebView2_19 methods:
// 120: put_MemoryUsageTargetLevel
unsafe fn wv19_put_memory_usage_target_level(wv: *mut c_void, level: i32) {
    let wv19 = com_query_interface(wv, &IID_WEBVIEW2_19);
    if !wv19.is_null() {
        type FnTy = unsafe extern "system" fn(*mut c_void, i32) -> i32;
        let f: FnTy = std::mem::transmute(vtbl_slot(wv19, 120));
        let _ = f(wv19, level);
        com_release(wv19);
    }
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

    let settings4 = com_query_interface(settings, &IID_SETTINGS4);
    if !settings4.is_null() {
        settings_put_bool(settings4, 26, false); // IsPasswordAutosaveEnabled
        settings_put_bool(settings4, 28, false); // IsGeneralAutofillEnabled
        com_release(settings4);
    }

    let settings5 = com_query_interface(settings, &IID_SETTINGS5);
    if !settings5.is_null() {
        settings_put_bool(settings5, 30, false); // IsPinchZoomEnabled
        com_release(settings5);
    }

    let settings6 = com_query_interface(settings, &IID_SETTINGS6);
    if !settings6.is_null() {
        settings_put_bool(settings6, 32, false); // IsSwipeNavigationEnabled
        com_release(settings6);
    }

    let settings8 = com_query_interface(settings, &IID_SETTINGS8);
    if !settings8.is_null() {
        settings_put_bool(settings8, 36, false); // IsReputationCheckingRequired (SmartScreen)
        com_release(settings8);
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
    const VTBL: ComHandlerVtbl<A, B> = ComHandlerVtbl {
        query_interface: Self::qi,
        add_ref: Self::add_ref,
        release: Self::release,
        invoke: Self::invoke,
    };

    fn new(iid: Guid, callback: impl Fn(A, B) -> i32 + 'static) -> *mut c_void {
        let obj = Box::new(Self {
            lp_vtbl: &Self::VTBL as *const ComHandlerVtbl<A, B>,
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
// Raw COM ICoreWebView2EnvironmentOptions implementation (zero crates)
// ---------------------------------------------------------------------------

#[repr(C)]
struct EnvOptionsVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_additional_browser_args: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32,
    put_additional_browser_args: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
    get_language: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32,
    put_language: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
    get_target_version: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32,
    put_target_version: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
    get_allow_sso: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
    put_allow_sso: unsafe extern "system" fn(*mut c_void, i32) -> i32,
}

#[repr(C)]
struct EnvOptions {
    lp_vtbl: *const EnvOptionsVtbl,
    ref_count: AtomicU32,
    browser_args: &'static str,
    target_version: &'static str,
    #[cfg(test)]
    args_queried: AtomicU32,
}

impl EnvOptions {
    const VTBL: EnvOptionsVtbl = EnvOptionsVtbl {
        query_interface: Self::qi,
        add_ref: Self::add_ref,
        release: Self::release,
        get_additional_browser_args: Self::get_additional_browser_args,
        put_additional_browser_args: Self::put_str_noop,
        get_language: Self::get_null_str,
        put_language: Self::put_str_noop,
        get_target_version: Self::get_target_version,
        put_target_version: Self::put_str_noop,
        get_allow_sso: Self::get_allow_sso,
        put_allow_sso: Self::put_bool_noop,
    };

    fn new(browser_args: &'static str, target_version: &'static str) -> *mut c_void {
        let obj = Box::new(Self {
            lp_vtbl: &Self::VTBL as *const EnvOptionsVtbl,
            ref_count: AtomicU32::new(1),
            browser_args,
            target_version,
            #[cfg(test)]
            args_queried: AtomicU32::new(0),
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
        if req == IID_IUNKNOWN || req == IID_ENVIRONMENT_OPTIONS {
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

    unsafe extern "system" fn get_additional_browser_args(
        this: *mut c_void,
        out: *mut *mut u16,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        let me = &*(this as *const Self);
        #[cfg(test)]
        me.args_queried.fetch_add(1, Ordering::Relaxed);
        *out = alloc_co_task_wide(me.browser_args);
        S_OK
    }

    unsafe extern "system" fn get_target_version(
        this: *mut c_void,
        out: *mut *mut u16,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        let me = &*(this as *const Self);
        *out = alloc_co_task_wide(me.target_version);
        S_OK
    }

    unsafe extern "system" fn get_null_str(_this: *mut c_void, out: *mut *mut u16) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        *out = null_mut();
        S_OK
    }

    unsafe extern "system" fn put_str_noop(_this: *mut c_void, _val: *const u16) -> i32 {
        S_OK
    }

    unsafe extern "system" fn get_allow_sso(_this: *mut c_void, out: *mut i32) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        *out = 0;
        S_OK
    }

    unsafe extern "system" fn put_bool_noop(_this: *mut c_void, _val: i32) -> i32 {
        S_OK
    }
}

struct CachedWebViewLoader {
    runtime_type: i32,
    target_version: String,
    create_env: CreateWebViewEnvFn,
}

static WEBVIEW_LOADER: OnceLock<Result<CachedWebViewLoader, String>> = OnceLock::new();

fn version_from_dll_path(dll_path: &Path) -> String {
    for ancestor in dll_path.ancestors().skip(1) {
        if let Some(name) = ancestor.file_name().and_then(|n| n.to_str()) {
            if parse_version_tuple(name).is_some() {
                return name.to_string();
            }
        }
    }
    "114.0.1823.32".to_string()
}

fn load_webview_runtime() -> Result<&'static CachedWebViewLoader, String> {
    let res = WEBVIEW_LOADER.get_or_init(|| {
        let (dll_path, runtime_type) = find_embedded_webview_dll().ok_or_else(|| {
            "Microsoft Edge WebView2 Runtime not found. Please install Edge WebView2 Runtime."
                .to_string()
        })?;
        let target_version = version_from_dll_path(&dll_path);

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
        Ok(CachedWebViewLoader {
            runtime_type,
            target_version,
            create_env,
        })
    });
    res.as_ref().map_err(|e| e.clone())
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
// Public API
// ---------------------------------------------------------------------------

pub const RUNTIME_HELP: &str = "Usage Watch could not start Microsoft Edge WebView2. Install or repair the Evergreen WebView2 Runtime at https://developer.microsoft.com/microsoft-edge/webview2/ and reopen Usage Watch.";

pub enum WebViewEvent {
    StartupFailed,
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
    suspended: Cell<bool>,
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
        let loader = load_webview_runtime()?;
        let runtime_type = loader.runtime_type;
        let create_env = loader.create_env;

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
            pending_visible: Cell::new(false),
            suspended: Cell::new(false),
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
        let env_options = EnvOptions::new(WEBVIEW2_BROWSER_ARGS, &loader.target_version);
        let mut hr = unsafe {
            create_env(
                1,
                runtime_type,
                user_data_wide.as_ptr(),
                env_options,
                env_handler,
            )
        };
        unsafe {
            com_release(env_options);
        }
        if hr < 0 {
            hr = unsafe {
                create_env(
                    1,
                    runtime_type,
                    user_data_wide.as_ptr(),
                    null_mut(),
                    env_handler,
                )
            };
        }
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

    pub fn suspend(&self) {
        self.pending_visible.set(false);
        let was_suspended = self.suspended.replace(true);
        if self.closed.get() {
            return;
        }
        let ctrl = self.controller.get();
        if !ctrl.is_null() {
            unsafe {
                controller_put_is_visible(ctrl, false);
            }
        }
        if was_suspended {
            return;
        }
        let wv = self.webview.get();
        if !wv.is_null() {
            let handler = ComHandler::<i32, i32>::new(IID_TRY_SUSPEND_COMPLETED, |_hr, _ok| S_OK);
            unsafe {
                let _ = wv3_try_suspend(wv, handler);
                com_release(handler);
            }
        }
    }

    pub fn resume(&self) {
        let was_suspended = self.suspended.replace(false);
        self.pending_visible.set(true);
        if self.closed.get() {
            return;
        }
        if was_suspended {
            let wv = self.webview.get();
            if !wv.is_null() {
                unsafe {
                    let _ = wv3_resume(wv);
                }
            }
        }
        let ctrl = self.controller.get();
        if !ctrl.is_null() {
            unsafe {
                controller_put_is_visible(ctrl, true);
            }
        }
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended.get()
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
        // Never wake a suspended/hidden WebView2 for background push events;
        // invoke responses are allowed so in-flight requests never hang.
        if self.suspended.get() && json.get_str("type") != Some("response") {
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

fn startup_failed(weak: &Weak<RefCell<WebViewHost>>) {
    if let Some(host) = weak.upgrade() {
        let callback = Rc::clone(&host.borrow().on_event);
        callback(WebViewEvent::StartupFailed);
    }
}

fn on_environment_created(weak_host: &Weak<RefCell<WebViewHost>>, hr: i32, env_ptr: *mut c_void) {
    if hr < 0 || env_ptr.is_null() {
        startup_failed(weak_host);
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
        if env_create_controller(env_ptr, hwnd, ctrl_handler) < 0 {
            startup_failed(weak_host);
        }
        com_release(ctrl_handler);
    }
}

fn on_controller_created(
    weak_host: &Weak<RefCell<WebViewHost>>,
    hr: i32,
    ctrl_ptr: *mut c_void,
) {
    if hr < 0 || ctrl_ptr.is_null() {
        startup_failed(weak_host);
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
            drop(host);
            startup_failed(weak_host);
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

        // Settings hardening + low memory usage target
        configure_settings(wv_ptr, devtools);
        wv19_put_memory_usage_target_level(wv_ptr, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);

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
        let _ = wv_add_script_on_doc_created(wv_ptr, &crate::platform::preload::build_preload_script());

        // 8. Navigate to embedded app entry point
        if wv_navigate(wv_ptr, APP_ENTRY_URL) < 0 {
            startup_failed(weak_host);
            return;
        }

        // 9. Flush any messages queued before controller initialization completed
        for msg in queued_msgs {
            let _ = wv_post_web_message_as_json(wv_ptr, &msg);
        }

        // 10. If hidden/minimized while controller was still spinning up, suspend now
        if host_rc.borrow().suspended.get() {
            let handler = ComHandler::<i32, i32>::new(IID_TRY_SUSPEND_COMPLETED, |_hr, _ok| S_OK);
            let _ = wv3_try_suspend(wv_ptr, handler);
            com_release(handler);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_handler_shares_static_vtable() {
        let h1 = ComHandler::<i32, i32>::new(IID_TRY_SUSPEND_COMPLETED, |_, _| S_OK);
        let h2 = ComHandler::<i32, i32>::new(IID_TRY_SUSPEND_COMPLETED, |_, _| S_OK);
        unsafe {
            let v1 = *(h1 as *const *const c_void);
            let v2 = *(h2 as *const *const c_void);
            assert_eq!(v1, v2, "ComHandler instances must share a single static vtable");
            com_release(h1);
            com_release(h2);
        }
    }

    #[test]
    fn env_options_com_contract() {
        let opts = EnvOptions::new(WEBVIEW2_BROWSER_ARGS, "131.0.2903.40");
        unsafe {
            let qi_opts = com_query_interface(opts, &IID_ENVIRONMENT_OPTIONS);
            assert_eq!(qi_opts, opts);
            com_release(qi_opts);

            let qi_unk = com_query_interface(opts, &IID_IUNKNOWN);
            assert_eq!(qi_unk, opts);
            com_release(qi_unk);

            let qi_other = com_query_interface(opts, &IID_WEBVIEW2_19);
            assert!(qi_other.is_null());

            type GetStrFn = unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32;
            type GetBoolFn = unsafe extern "system" fn(*mut c_void, *mut i32) -> i32;

            let get_args: GetStrFn = std::mem::transmute(vtbl_slot(opts, 3));
            let mut ptr: *mut u16 = null_mut();
            assert_eq!(get_args(opts, &mut ptr), S_OK);
            assert!(!ptr.is_null());
            let args_str = pwstr_to_string_and_free(ptr);
            assert!(args_str.contains("--disable-gpu"));
            assert!(args_str.contains("--renderer-process-limit=1"));
            assert!(args_str.contains("--js-flags=--max-old-space-size=32"));
            assert!(args_str.contains("--disk-cache-size=1"));

            let get_lang: GetStrFn = std::mem::transmute(vtbl_slot(opts, 5));
            let mut lang: *mut u16 = 1usize as *mut u16;
            assert_eq!(get_lang(opts, &mut lang), S_OK);
            assert!(lang.is_null());

            let get_ver: GetStrFn = std::mem::transmute(vtbl_slot(opts, 7));
            let mut ver: *mut u16 = null_mut();
            assert_eq!(get_ver(opts, &mut ver), S_OK);
            assert!(!ver.is_null());
            assert_eq!(pwstr_to_string_and_free(ver), "131.0.2903.40");

            let get_sso: GetBoolFn = std::mem::transmute(vtbl_slot(opts, 9));
            let mut sso: i32 = 1;
            assert_eq!(get_sso(opts, &mut sso), S_OK);
            assert_eq!(sso, 0);

            com_release(opts);
        }
    }

    #[test]
    fn version_extraction_from_dll_path() {
        let p = Path::new(r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\159.0.4402.55\EBWebView\x64\EmbeddedBrowserWebView.dll");
        assert_eq!(version_from_dll_path(p), "159.0.4402.55");
        let p2 = Path::new(r"C:\custom\EmbeddedBrowserWebView.dll");
        assert_eq!(version_from_dll_path(p2), "114.0.1823.32");
    }

    #[test]
    fn live_create_env_accepts_env_options() {
        #[link(name = "ole32")]
        extern "system" {
            fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
            fn CoUninitialize();
        }
        let Ok(loader) = load_webview_runtime() else {
            return;
        };
        unsafe {
            let _ = CoInitializeEx(null_mut(), 0x2); // COINIT_APARTMENTTHREADED
        }
        let tmp_dir = std::env::temp_dir().join(format!("uw-wv2-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let user_data_wide = to_wide(&tmp_dir.to_string_lossy());
        let env_options = EnvOptions::new(WEBVIEW2_BROWSER_ARGS, &loader.target_version);
        let env_handler = ComHandler::<i32, *mut c_void>::new(
            IID_CREATE_ENV_COMPLETED,
            |_hr, _env| S_OK,
        );
        let hr = unsafe {
            (loader.create_env)(
                1,
                loader.runtime_type,
                user_data_wide.as_ptr(),
                env_options,
                env_handler,
            )
        };
        let queried = unsafe { (&*(env_options as *const EnvOptions)).args_queried.load(Ordering::Relaxed) };
        unsafe {
            com_release(env_options);
            com_release(env_handler);
            CoUninitialize();
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(
            hr >= 0,
            "CreateWebViewEnvironmentWithOptionsInternal rejected EnvOptions with HRESULT 0x{:08X} (target_version={})",
            hr as u32,
            loader.target_version
        );
        assert!(
            queried > 0,
            "CreateWebViewEnvironmentWithOptionsInternal did not call get_AdditionalBrowserArguments!"
        );
    }
}
