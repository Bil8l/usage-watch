use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use crate::json::Json;
use crate::win32::process::to_wide;
use crate::win32::tray::{
    create_tray_hicon, show_tray_context_menu, TrayCommand, TrayIcon, TrayMenuState,
};
use crate::win32::webview::{WebViewEvent, WebViewHost};

pub const DEFAULT_WIDTH: i32 = 344;
pub const DEFAULT_HEIGHT: i32 = 380;
pub const MIN_WIDTH: i32 = 240;
pub const MIN_HEIGHT: i32 = 96;
pub const MARGIN: i32 = 14;
pub const WINDOW_CLASS_NAME: &str = "UsageWatchMainWindow";
pub const WM_APP_UI_TASK: u32 = 0x8001;
pub const WM_APP_TRAY: u32 = 0x8002;
pub const WM_APP_ACTIVATE: u32 = 0x8003;

const DARK_BG_HEX: &str = "#0E1014";
const LIGHT_BG_HEX: &str = "#EFF2F6";
const DARK_BG_COLORREF: u32 = 0x0014_100E; // 0x00BBGGRR for #0E1014
const LIGHT_BG_COLORREF: u32 = 0x00F6_F2EF; // 0x00BBGGRR for #EFF2F6

const CS_VREDRAW: u32 = 0x0001;
const CS_HREDRAW: u32 = 0x0002;

const WS_POPUP: u32 = 0x8000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_THICKFRAME: u32 = 0x0004_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;

const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_APPWINDOW: u32 = 0x0004_0000;
const WS_EX_LAYERED: u32 = 0x0008_0000;

const LWA_ALPHA: u32 = 0x0000_0002;

const SW_HIDE: i32 = 0;
const SW_SHOW: i32 = 5;
const SW_RESTORE: i32 = 9;

const HWND_TOPMOST: isize = -1;
const HWND_NOTOPMOST: isize = -2;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_FRAMECHANGED: u32 = 0x0020;

const GWL_EXSTYLE: i32 = -20;
const GWLP_USERDATA: i32 = -21;
const IDC_ARROW: usize = 32512;

const WM_DESTROY: u32 = 0x0002;
const WM_MOVE: u32 = 0x0003;
const WM_SIZE: u32 = 0x0005;
const WM_CLOSE: u32 = 0x0010;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_SHOWWINDOW: u32 = 0x0018;
const WM_GETMINMAXINFO: u32 = 0x0024;
const WM_CONTEXTMENU: u32 = 0x007B;
const WM_DISPLAYCHANGE: u32 = 0x007E;
const WM_NCDESTROY: u32 = 0x0082;
const WM_NCCALCSIZE: u32 = 0x0083;
const WM_NCLBUTTONDOWN: u32 = 0x00A1;
const WM_TIMER: u32 = 0x0113;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_ENTERSIZEMOVE: u32 = 0x0231;
const WM_EXITSIZEMOVE: u32 = 0x0232;
const WM_DPICHANGED: u32 = 0x02E0;
const NIN_BALLOONUSERCLICK: u32 = 0x0405;

const SIZE_MINIMIZED: usize = 1;

const HTCAPTION: usize = 2;
const HTLEFT: usize = 10;
const HTRIGHT: usize = 11;
const HTTOP: usize = 12;
const HTTOPLEFT: usize = 13;
const HTTOPRIGHT: usize = 14;
const HTBOTTOM: usize = 15;
const HTBOTTOMLEFT: usize = 16;
const HTBOTTOMRIGHT: usize = 17;

const MONITOR_DEFAULTTOPRIMARY: u32 = 1;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const MDT_EFFECTIVE_DPI: u32 = 0;

const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWCP_ROUND: u32 = 2;

const TIMER_SAVE_BOUNDS: usize = 2;
const TIMER_IDLE_TEARDOWN: usize = 3;
const IDLE_TEARDOWN_MS: u32 = 60_000;

const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;
const PROCESS_PER_MONITOR_DPI_AWARE: i32 = 2;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct MinMaxInfo {
    pt_reserved: Point,
    pt_max_size: Point,
    pt_max_position: Point,
    pt_min_track_size: Point,
    pt_max_track_size: Point,
}

#[repr(C)]
struct MonitorInfo {
    cb_size: u32,
    rc_monitor: Rect,
    rc_work: Rect,
    dw_flags: u32,
}

#[repr(C)]
struct Margins {
    cx_left_width: i32,
    cx_right_width: i32,
    cy_top_height: i32,
    cy_bottom_height: i32,
}

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: unsafe extern "system" fn(isize, u32, usize, isize) -> isize,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: isize,
    h_icon: isize,
    h_cursor: isize,
    hbr_background: isize,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: isize,
}

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
    lprivate: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
    fn GetProcAddress(hmodule: isize, lp_proc_name: *const u8) -> *const c_void;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        hwnd_parent: isize,
        hmenu: isize,
        hinstance: isize,
        lpparam: *mut c_void,
    ) -> isize;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn GetMessageW(lpmsg: *mut Msg, hwnd: isize, wmsg_filter_min: u32, wmsg_filter_max: u32) -> i32;
    fn TranslateMessage(lpmsg: *const Msg) -> i32;
    fn DispatchMessageW(lpmsg: *const Msg) -> isize;
    fn PostQuitMessage(n_exit_code: i32);
    fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn RegisterWindowMessageW(lp_string: *const u16) -> u32;
    fn ShowWindow(hwnd: isize, n_cmd_show: i32) -> i32;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn IsIconic(hwnd: isize) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn SetWindowPos(
        hwnd: isize,
        hwnd_insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        uflags: u32,
    ) -> i32;
    fn GetWindowRect(hwnd: isize, lp_rect: *mut Rect) -> i32;
    fn GetClientRect(hwnd: isize, lp_rect: *mut Rect) -> i32;
    fn InvalidateRect(hwnd: isize, lp_rect: *const Rect, b_erase: i32) -> i32;
    fn SetLayeredWindowAttributes(hwnd: isize, cr_key: u32, b_alpha: u8, dw_flags: u32) -> i32;
    fn SetWindowLongPtrW(hwnd: isize, n_index: i32, dw_new_long: isize) -> isize;
    fn GetWindowLongPtrW(hwnd: isize, n_index: i32) -> isize;
    fn ReleaseCapture() -> i32;
    fn SetTimer(
        hwnd: isize,
        n_id_event: usize,
        u_elapse: u32,
        lp_timer_func: *const c_void,
    ) -> usize;
    fn KillTimer(hwnd: isize, u_id_event: usize) -> i32;
    fn LoadCursorW(hinstance: isize, lp_cursor_name: *const u16) -> isize;
    fn LoadIconW(hinstance: isize, lp_icon_name: *const u16) -> isize;
    fn LoadImageW(
        hinst: isize,
        name: *const u16,
        img_type: u32,
        cx: i32,
        cy: i32,
        fu_load: u32,
    ) -> isize;
    fn FillRect(hdc: isize, lprc: *const Rect, hbr: isize) -> i32;
    fn GetCursorPos(lp_point: *mut Point) -> i32;
    fn MonitorFromPoint(pt: Point, dw_flags: u32) -> isize;
    fn MonitorFromWindow(hwnd: isize, dw_flags: u32) -> isize;
    fn GetMonitorInfoW(hmonitor: isize, lpmi: *mut MonitorInfo) -> i32;
    fn EnumDisplayMonitors(
        hdc: isize,
        lprc_clip: *const Rect,
        lpfn_enum: unsafe extern "system" fn(isize, isize, *mut Rect, isize) -> i32,
        dw_data: isize,
    ) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(color: u32) -> isize;
    fn DeleteObject(ho: isize) -> i32;
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: isize,
        dw_attribute: u32,
        pv_attribute: *const c_void,
        cb_attribute: u32,
    ) -> i32;
    fn DwmExtendFrameIntoClientArea(hwnd: isize, p_mar_inset: *const Margins) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn OleInitialize(pv_reserved: *mut c_void) -> i32;
}

#[link(name = "shcore")]
extern "system" {
    fn GetDpiForMonitor(
        hmonitor: isize,
        dpi_type: u32,
        dpi_x: *mut u32,
        dpi_y: *mut u32,
    ) -> i32;
    fn SetProcessDpiAwareness(value: i32) -> i32;
}

// ---------------------------------------------------------------------------
// DipRect + Monitor / WorkArea DIP Helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DipRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl DipRect {
    pub fn to_json(&self) -> Json {
        crate::json_obj! {
            "x" => self.x,
            "y" => self.y,
            "width" => self.width,
            "height" => self.height,
        }
    }

    pub fn from_json(j: &Json) -> Option<Self> {
        let x = j.get_f64("x")?;
        let y = j.get_f64("y")?;
        let width = j.get_f64("width").unwrap_or(DEFAULT_WIDTH as f64);
        let height = j.get_f64("height").unwrap_or(DEFAULT_HEIGHT as f64);
        Some(Self {
            x: x.round() as i32,
            y: y.round() as i32,
            width: width.round() as i32,
            height: height.round() as i32,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct MonitorDip {
    work_phys: Rect,
    work_dip: DipRect,
    scale: f64,
}

fn enable_dpi_awareness() {
    unsafe {
        let user32_name = to_wide("user32.dll");
        let hmod = GetModuleHandleW(user32_name.as_ptr());
        if hmod != 0 {
            let proc_ptr = GetProcAddress(hmod, b"SetProcessDpiAwarenessContext\0".as_ptr());
            if !proc_ptr.is_null() {
                type SetCtxFn = unsafe extern "system" fn(isize) -> i32;
                let f: SetCtxFn = std::mem::transmute(proc_ptr);
                if f(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) != 0 {
                    return;
                }
            }
        }
        let _ = SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE);
    }
}

fn monitor_scale(hmon: isize) -> f64 {
    if hmon == 0 {
        return 1.0;
    }
    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    let hr = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    if hr >= 0 && dpi_x >= 48 {
        (dpi_x as f64) / 96.0
    } else {
        1.0
    }
}

fn monitor_dip_from_handle(hmon: isize) -> Option<MonitorDip> {
    if hmon == 0 {
        return None;
    }
    let mut mi: MonitorInfo = unsafe { zeroed() };
    mi.cb_size = size_of::<MonitorInfo>() as u32;
    if unsafe { GetMonitorInfoW(hmon, &mut mi) } == 0 {
        return None;
    }
    let scale = monitor_scale(hmon);
    let wa = mi.rc_work;
    let work_dip = DipRect {
        x: ((wa.left as f64) / scale).round() as i32,
        y: ((wa.top as f64) / scale).round() as i32,
        width: (((wa.right - wa.left) as f64) / scale).round() as i32,
        height: (((wa.bottom - wa.top) as f64) / scale).round() as i32,
    };
    Some(MonitorDip {
        work_phys: wa,
        work_dip,
        scale,
    })
}

fn enumerate_monitors() -> Vec<MonitorDip> {
    unsafe extern "system" fn enum_proc(
        hmon: isize,
        _hdc: isize,
        _rc: *mut Rect,
        lparam: isize,
    ) -> i32 {
        let list = &mut *(lparam as *mut Vec<MonitorDip>);
        if let Some(m) = monitor_dip_from_handle(hmon) {
            list.push(m);
        }
        1
    }

    let mut list: Vec<MonitorDip> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            0,
            null(),
            enum_proc,
            (&mut list as *mut Vec<MonitorDip>) as isize,
        );
    }
    list
}

fn primary_monitor_dip() -> MonitorDip {
    let hmon = unsafe { MonitorFromPoint(Point { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    monitor_dip_from_handle(hmon).unwrap_or(MonitorDip {
        work_phys: Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        },
        work_dip: DipRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        },
        scale: 1.0,
    })
}

fn monitor_for_cursor() -> MonitorDip {
    let mut pt = Point { x: 0, y: 0 };
    unsafe {
        GetCursorPos(&mut pt);
    }
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    monitor_dip_from_handle(hmon).unwrap_or_else(primary_monitor_dip)
}

fn monitor_for_dip_rect(bounds: DipRect) -> MonitorDip {
    let monitors = enumerate_monitors();
    if monitors.is_empty() {
        return primary_monitor_dip();
    }
    let bw = bounds.width.max(MIN_WIDTH);
    let bh = bounds.height.max(MIN_HEIGHT);
    let bx2 = bounds.x + bw;
    let by2 = bounds.y + bh;

    let mut best_area: i64 = -1;
    let mut best_mon = monitors[0];
    for m in &monitors {
        let wa = m.work_dip;
        let ix1 = bounds.x.max(wa.x);
        let iy1 = bounds.y.max(wa.y);
        let ix2 = bx2.min(wa.x + wa.width);
        let iy2 = by2.min(wa.y + wa.height);
        let area = if ix2 > ix1 && iy2 > iy1 {
            (ix2 - ix1) as i64 * (iy2 - iy1) as i64
        } else {
            0
        };
        if area > best_area {
            best_area = area;
            best_mon = *m;
        }
    }
    if best_area > 0 {
        return best_mon;
    }

    // Fallback: nearest monitor center
    let cx = bounds.x + bw / 2;
    let cy = bounds.y + bh / 2;
    monitors
        .into_iter()
        .min_by_key(|m| {
            let mx = m.work_dip.x + m.work_dip.width / 2;
            let my = m.work_dip.y + m.work_dip.height / 2;
            let dx = (cx - mx) as i64;
            let dy = (cy - my) as i64;
            dx * dx + dy * dy
        })
        .unwrap_or_else(primary_monitor_dip)
}

fn dip_to_phys(bounds: DipRect, mon: &MonitorDip) -> Rect {
    let left =
        mon.work_phys.left + (((bounds.x - mon.work_dip.x) as f64) * mon.scale).round() as i32;
    let top =
        mon.work_phys.top + (((bounds.y - mon.work_dip.y) as f64) * mon.scale).round() as i32;
    let width = ((bounds.width as f64) * mon.scale).round() as i32;
    let height = ((bounds.height as f64) * mon.scale).round() as i32;
    Rect {
        left,
        top,
        right: left + width.max(1),
        bottom: top + height.max(1),
    }
}

fn phys_to_dip(rect: Rect, mon: &MonitorDip) -> DipRect {
    let x = mon.work_dip.x + (((rect.left - mon.work_phys.left) as f64) / mon.scale).round() as i32;
    let y = mon.work_dip.y + (((rect.top - mon.work_phys.top) as f64) / mon.scale).round() as i32;
    let width = (((rect.right - rect.left) as f64) / mon.scale).round() as i32;
    let height = (((rect.bottom - rect.top) as f64) / mon.scale).round() as i32;
    DipRect {
        x,
        y,
        width: width.max(MIN_WIDTH),
        height: height.max(MIN_HEIGHT),
    }
}

pub fn clamp_bounds_to_display(bounds: DipRect) -> DipRect {
    let mon = monitor_for_dip_rect(bounds);
    let wa = mon.work_dip;
    let max_w = (wa.width - MARGIN).max(MIN_WIDTH);
    let max_h = (wa.height - MARGIN).max(MIN_HEIGHT);
    let width = bounds.width.clamp(MIN_WIDTH, max_w);
    let height = bounds.height.clamp(MIN_HEIGHT, max_h);
    let x = bounds.x.clamp(wa.x, (wa.x + wa.width - width).max(wa.x));
    let y = bounds.y.clamp(wa.y, (wa.y + wa.height - height).max(wa.y));
    DipRect {
        x,
        y,
        width,
        height,
    }
}

pub fn is_bounds_visible(bounds: DipRect) -> bool {
    let monitors = enumerate_monitors();
    if monitors.is_empty() {
        return true;
    }
    let w = if bounds.width > 0 {
        bounds.width
    } else {
        DEFAULT_WIDTH
    };
    let cx = bounds.x + w.min(120) / 2;
    let cy = bounds.y + 40;
    monitors.iter().any(|m| {
        let wa = m.work_dip;
        cx >= wa.x && cx <= wa.x + wa.width && cy >= wa.y && cy <= wa.y + wa.height
    })
}

pub fn get_default_corner_bounds(width: i32, height: i32, corner: &str) -> DipRect {
    let mon = monitor_for_cursor();
    let wa = mon.work_dip;
    let w = width.clamp(MIN_WIDTH, (wa.width - MARGIN * 2).max(MIN_WIDTH));
    let h = height.clamp(MIN_HEIGHT, (wa.height - MARGIN * 2).max(MIN_HEIGHT));

    let (x, y) = match corner {
        "top-left" => (wa.x + MARGIN, wa.y + MARGIN),
        "bottom-left" => (wa.x + MARGIN, wa.y + wa.height - h - MARGIN),
        "bottom-right" => (wa.x + wa.width - w - MARGIN, wa.y + wa.height - h - MARGIN),
        _ => (wa.x + wa.width - w - MARGIN, wa.y + MARGIN),
    };
    DipRect {
        x,
        y,
        width: w,
        height: h,
    }
}

pub fn get_window_bounds_for_config(saved: Option<DipRect>) -> DipRect {
    if let Some(b) = saved {
        if is_bounds_visible(b) {
            return clamp_bounds_to_display(b);
        }
    }
    get_default_corner_bounds(DEFAULT_WIDTH, DEFAULT_HEIGHT, "top-right")
}

// ---------------------------------------------------------------------------
// Cross-thread UI task posting
// ---------------------------------------------------------------------------

pub fn post_ui_task(hwnd: isize, f: impl FnOnce() + Send + 'static) {
    if hwnd == 0 {
        return;
    }
    let boxed: Box<Box<dyn FnOnce() + Send + 'static>> = Box::new(Box::new(f));
    let raw = Box::into_raw(boxed);
    let ok = unsafe { PostMessageW(hwnd, WM_APP_UI_TASK, 0, raw as isize) };
    if ok == 0 {
        unsafe {
            drop(Box::from_raw(raw));
        }
    }
}

// ---------------------------------------------------------------------------
// Window Callbacks & AppWindow
// ---------------------------------------------------------------------------

pub struct WindowCallbacks {
    pub on_webview_event: Box<dyn Fn(WebViewEvent)>,
    pub on_tray_command: Box<dyn Fn(TrayCommand)>,
    pub on_balloon_click: Box<dyn Fn()>,
    pub on_bounds_changed: Box<dyn Fn(DipRect)>,
    pub on_visibility_changed: Box<dyn Fn(bool)>,
    pub on_query_tray_state: Box<dyn Fn() -> TrayMenuState>,
    pub on_before_quit: Box<dyn Fn()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VerticalAnchor {
    Top,
    Bottom,
}

pub struct AppWindow {
    hwnd: isize,
    epoch: Instant,
    devtools: bool,
    is_light: Cell<bool>,
    is_quitting: Cell<bool>,
    last_visible: Cell<bool>,
    vertical_anchor: Cell<Option<VerticalAnchor>>,
    footer_origin: Cell<Option<(DipRect, DipRect)>>,
    programmatic_resize_until_ms: Cell<u64>,
    webview: RefCell<Option<Rc<RefCell<WebViewHost>>>>,
    tray: RefCell<Option<TrayIcon>>,
    on_webview_event: Rc<dyn Fn(WebViewEvent)>,
    on_tray_command: Rc<dyn Fn(TrayCommand)>,
    on_balloon_click: Rc<dyn Fn()>,
    on_bounds_changed: Rc<dyn Fn(DipRect)>,
    on_visibility_changed: Rc<dyn Fn(bool)>,
    on_query_tray_state: Rc<dyn Fn() -> TrayMenuState>,
    on_before_quit: Rc<dyn Fn()>,
}

impl AppWindow {
    pub fn create(
        bounds: DipRect,
        pinned: bool,
        opacity: f64,
        is_light: bool,
        devtools: bool,
        callbacks: WindowCallbacks,
    ) -> Result<Rc<RefCell<AppWindow>>, String> {
        enable_dpi_awareness();

        // WebView2 requires STA + OLE initialized on the UI thread (HTML5 Drag-and-Drop).
        unsafe {
            let _ = OleInitialize(null_mut());
        }

        let hinstance = unsafe { GetModuleHandleW(null()) };
        let class_wide = to_wide(WINDOW_CLASS_NAME);
        let title_wide = to_wide("Usage Watch");

        // Register TaskbarCreated message for Explorer restart resilience.
        if TASKBAR_CREATED_MSG.load(Ordering::Relaxed) == 0 {
            let tb_name = to_wide("TaskbarCreated");
            let msg_id = unsafe { RegisterWindowMessageW(tb_name.as_ptr()) };
            TASKBAR_CREATED_MSG.store(msg_id, Ordering::Relaxed);
        }

        const IMAGE_ICON: u32 = 1;
        const LR_DEFAULTCOLOR: u32 = 0x0000_0000;
        let app_icon = unsafe {
            let res_icon = LoadImageW(hinstance, 1usize as *const u16, IMAGE_ICON, 32, 32, LR_DEFAULTCOLOR);
            if res_icon != 0 {
                res_icon
            } else {
                let fallback = LoadIconW(hinstance, 1usize as *const u16);
                if fallback != 0 {
                    fallback
                } else {
                    create_tray_hicon("#70EBC0", 32)
                }
            }
        };
        let app_icon_sm = unsafe {
            let res_sm = LoadImageW(hinstance, 1usize as *const u16, IMAGE_ICON, 16, 16, LR_DEFAULTCOLOR);
            if res_sm != 0 {
                res_sm
            } else {
                create_tray_hicon("#70EBC0", 16)
            }
        };

        let wc = WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfn_wnd_proc: wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinstance,
            h_icon: app_icon,
            h_cursor: unsafe { LoadCursorW(0, IDC_ARROW as *const u16) },
            hbr_background: 0,
            lpsz_menu_name: null(),
            lpsz_class_name: class_wide.as_ptr(),
            h_icon_sm: app_icon_sm,
        };
        unsafe {
            RegisterClassExW(&wc);
        }

        let clamped = clamp_bounds_to_display(bounds);
        let mon = monitor_for_dip_rect(clamped);
        let phys = dip_to_phys(clamped, &mon);

        let clamped_opacity = opacity.clamp(0.2, 1.0);
        let needs_layered = clamped_opacity < 0.999;

        let style = WS_POPUP | WS_THICKFRAME | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let mut ex_style = WS_EX_APPWINDOW;
        if needs_layered {
            ex_style |= WS_EX_LAYERED;
        }
        if pinned {
            ex_style |= WS_EX_TOPMOST;
        }

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class_wide.as_ptr(),
                title_wide.as_ptr(),
                style,
                phys.left,
                phys.top,
                phys.right - phys.left,
                phys.bottom - phys.top,
                0,
                0,
                hinstance,
                null_mut(),
            )
        };
        if hwnd == 0 {
            return Err("CreateWindowExW failed for main window".to_string());
        }

        // Apply opacity (only when translucent), Windows 11 rounded corners, DWM drop shadow, and dark/light attribute.
        unsafe {
            if needs_layered {
                let alpha = (clamped_opacity * 255.0).round() as u8;
                SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
            }
            let corner_pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner_pref as *const u32 as *const c_void,
                size_of::<u32>() as u32,
            );
            let dark_val: i32 = if is_light { 0 } else { 1 };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_val as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );
            let margins = Margins {
                cx_left_width: 1,
                cx_right_width: 1,
                cy_top_height: 1,
                cy_bottom_height: 1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            SetWindowPos(
                hwnd,
                if pinned { HWND_TOPMOST } else { HWND_NOTOPMOST },
                phys.left,
                phys.top,
                phys.right - phys.left,
                phys.bottom - phys.top,
                SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }

        let tray = TrayIcon::new(hwnd, WM_APP_TRAY);
        let bg_hex = if is_light { LIGHT_BG_HEX } else { DARK_BG_HEX };
        let on_webview_event: Rc<dyn Fn(WebViewEvent)> = Rc::from(callbacks.on_webview_event);

        let win = Rc::new(RefCell::new(AppWindow {
            hwnd,
            epoch: Instant::now(),
            devtools,
            is_light: Cell::new(is_light),
            is_quitting: Cell::new(false),
            last_visible: Cell::new(false),
            vertical_anchor: Cell::new(None),
            footer_origin: Cell::new(None),
            programmatic_resize_until_ms: Cell::new(0),
            webview: RefCell::new(None),
            tray: RefCell::new(Some(tray)),
            on_webview_event: Rc::clone(&on_webview_event),
            on_tray_command: Rc::from(callbacks.on_tray_command),
            on_balloon_click: Rc::from(callbacks.on_balloon_click),
            on_bounds_changed: Rc::from(callbacks.on_bounds_changed),
            on_visibility_changed: Rc::from(callbacks.on_visibility_changed),
            on_query_tray_state: Rc::from(callbacks.on_query_tray_state),
            on_before_quit: Rc::from(callbacks.on_before_quit),
        }));

        // Store a boxed Weak pointer in GWLP_USERDATA so WndProc can access AppWindow without a cycle.
        let weak_box = Box::into_raw(Box::new(Rc::downgrade(&win)));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, weak_box as isize);
        }

        let wv_cb = Rc::clone(&on_webview_event);
        let webview = WebViewHost::create(hwnd, bg_hex, devtools, Box::new(move |ev| wv_cb(ev)))
            .map_err(|_| crate::win32::webview::RUNTIME_HELP.to_string())?;
        *win.borrow().webview.borrow_mut() = Some(webview);

        Ok(win)
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn current_bounds_dip(&self) -> DipRect {
        let mut rect = Rect::default();
        unsafe {
            GetWindowRect(self.hwnd, &mut rect);
        }
        let hmon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        let mon = monitor_dip_from_handle(hmon).unwrap_or_else(primary_monitor_dip);
        phys_to_dip(rect, &mon)
    }

    fn apply_bounds_dip_on_mon(&self, bounds: DipRect, mon: &MonitorDip) {
        let phys = dip_to_phys(bounds, mon);
        unsafe {
            SetWindowPos(
                self.hwnd,
                0,
                phys.left,
                phys.top,
                phys.right - phys.left,
                phys.bottom - phys.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn apply_bounds_dip(&self, bounds: DipRect) {
        let mon = monitor_for_dip_rect(bounds);
        self.apply_bounds_dip_on_mon(bounds, &mon);
    }

    fn ensure_webview(&self, visible: bool) -> Option<Rc<RefCell<WebViewHost>>> {
        if let Some(existing) = self.webview.borrow().clone() {
            return Some(existing);
        }
        if self.is_quitting.get() {
            return None;
        }
        let bg_hex = if self.is_light.get() {
            LIGHT_BG_HEX
        } else {
            DARK_BG_HEX
        };
        let cb = Rc::clone(&self.on_webview_event);
        match WebViewHost::create(
            self.hwnd,
            bg_hex,
            self.devtools,
            Box::new(move |ev| cb(ev)),
        ) {
            Ok(wv) => {
                if visible {
                    wv.borrow().set_visible(true);
                }
                *self.webview.borrow_mut() = Some(Rc::clone(&wv));
                Some(wv)
            }
            Err(_) => None,
        }
    }

    fn schedule_idle_teardown(&self) {
        if self.is_quitting.get() || self.webview.borrow().is_none() {
            return;
        }
        unsafe {
            SetTimer(self.hwnd, TIMER_IDLE_TEARDOWN, IDLE_TEARDOWN_MS, null());
        }
    }

    fn cancel_idle_teardown(&self) {
        unsafe {
            KillTimer(self.hwnd, TIMER_IDLE_TEARDOWN);
        }
    }

    fn handle_idle_teardown_timer(&self) {
        self.cancel_idle_teardown();
        if self.is_visible() || self.is_quitting.get() {
            return;
        }
        if let Some(wv) = self.webview.borrow_mut().take() {
            wv.borrow_mut().close();
        }
    }

    fn notify_visibility(&self, visible: bool) {
        let prev = self.last_visible.replace(visible);
        if prev != visible {
            let cb = Rc::clone(&self.on_visibility_changed);
            cb(visible);
        }
    }

    pub fn show_and_focus(&self) {
        self.cancel_idle_teardown();
        // Resume or lazily recreate WebView2 BEFORE ShowWindow so any synchronous
        // WM_SHOWWINDOW -> on_visibility_changed(true) snapshot flush isn't dropped.
        if let Some(wv) = self.ensure_webview(true) {
            wv.borrow().resume();
        }
        unsafe {
            if IsIconic(self.hwnd) != 0 {
                ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                // On Windows, the first ShowWindow call in a process ignores nCmdShow
                // when launched with STARTF_USESHOWWINDOW=SW_HIDE (e.g. VBScript / shortcuts).
                ShowWindow(self.hwnd, SW_SHOW);
                if IsWindowVisible(self.hwnd) == 0 {
                    ShowWindow(self.hwnd, SW_SHOW);
                }
            }
            SetForegroundWindow(self.hwnd);
        }
        self.notify_visibility(true);
    }

    pub fn hide(&self) {
        if self.footer_origin.get().is_some() { self.set_footer_height(0); }
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
        if let Some(wv) = self.webview.borrow().clone() {
            wv.borrow().suspend();
        }
        self.schedule_idle_teardown();
        self.notify_visibility(false);
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 && IsIconic(self.hwnd) == 0 }
    }

    pub fn set_always_on_top(&self, pinned: bool) {
        unsafe {
            SetWindowPos(
                self.hwnd,
                if pinned { HWND_TOPMOST } else { HWND_NOTOPMOST },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn set_opacity(&self, opacity: f64) {
        let clamped = opacity.clamp(0.2, 1.0);
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            if clamped >= 0.999 {
                if (ex & WS_EX_LAYERED) != 0 {
                    SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, (ex & !WS_EX_LAYERED) as isize);
                    SetWindowPos(
                        self.hwnd,
                        0,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                    InvalidateRect(self.hwnd, null(), 1);
                }
            } else {
                if (ex & WS_EX_LAYERED) == 0 {
                    SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, (ex | WS_EX_LAYERED) as isize);
                }
                let alpha = (clamped * 255.0).round() as u8;
                SetLayeredWindowAttributes(self.hwnd, 0, alpha, LWA_ALPHA);
            }
        }
    }

    pub fn set_theme_bg(&self, is_light: bool) {
        self.is_light.set(is_light);
        let dark_val: i32 = if is_light { 0 } else { 1 };
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_val as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );
            InvalidateRect(self.hwnd, null(), 1);
        }
        let hex = if is_light { LIGHT_BG_HEX } else { DARK_BG_HEX };
        if let Some(wv) = self.webview.borrow().clone() {
            wv.borrow().set_background_color(hex);
        }
    }

    pub fn snap_to_corner(&self, corner: &str) {
        let cur = self.current_bounds_dip();
        let mon = monitor_for_dip_rect(cur);
        let wa = mon.work_dip;
        let w = cur.width.min((wa.width - MARGIN * 2).max(MIN_WIDTH));
        let h = cur.height.min((wa.height - MARGIN * 2).max(MIN_HEIGHT));

        let (x, y, anchor) = match corner {
            "top-left" => (wa.x + MARGIN, wa.y + MARGIN, VerticalAnchor::Top),
            "bottom-left" => (
                wa.x + MARGIN,
                wa.y + wa.height - h - MARGIN,
                VerticalAnchor::Bottom,
            ),
            "bottom-right" => (
                wa.x + wa.width - w - MARGIN,
                wa.y + wa.height - h - MARGIN,
                VerticalAnchor::Bottom,
            ),
            _ => (
                wa.x + wa.width - w - MARGIN,
                wa.y + MARGIN,
                VerticalAnchor::Top,
            ),
        };
        self.vertical_anchor.set(Some(anchor));

        let next = clamp_bounds_to_display(DipRect {
            x,
            y,
            width: w,
            height: h,
        });
        self.programmatic_resize_until_ms.set(self.now_ms() + 250);
        self.apply_bounds_dip_on_mon(next, &mon);
        let cb = Rc::clone(&self.on_bounds_changed);
        cb(next);
    }

    // Temporary footer frames must never become the user's saved window bounds.
    pub fn set_footer_height(&self, extra: i32) {
        let cur = self.current_bounds_dip();
        let mut base = cur;
        if let Some((origin, previous)) = self.footer_origin.get() {
            // Preserve a manual move or resize made while the ticket was visible.
            base.height = (origin.height + cur.height - previous.height).max(MIN_HEIGHT);
            base.y = origin.y + cur.y - previous.y;
        }
        let mon = monitor_for_dip_rect(base);
        let wa = mon.work_dip;
        let height = (base.height + extra.clamp(0, 64)).min(wa.height).max(base.height);
        let target = DipRect {
            height,
            y: base.y.min(wa.y + wa.height - height).max(wa.y),
            ..base
        };
        self.footer_origin.set((extra > 0).then_some((base, target)));
        if target != cur {
            self.programmatic_resize_until_ms.set(self.now_ms() + 250);
            self.apply_bounds_dip_on_mon(target, &mon);
        }
    }

    pub fn fit_view_width(&self, width: i32) {
        let cur = self.current_bounds_dip();
        let mon = monitor_for_dip_rect(cur);
        let wa = mon.work_dip;
        let width = width.clamp(MIN_WIDTH, (wa.width - MARGIN).max(MIN_WIDTH));
        let right = wa.x + wa.width - cur.x - cur.width < cur.x - wa.x;
        let x = if right { cur.x + cur.width - width } else { cur.x };
        let target = DipRect {
            x: x.clamp(wa.x, (wa.x + wa.width - width).max(wa.x)),
            width,
            ..cur
        };
        self.programmatic_resize_until_ms.set(self.now_ms() + 250);
        self.apply_bounds_dip_on_mon(target, &mon);
        (self.on_bounds_changed)(target);
    }

    pub fn fit_to_height(&self, desired: i32, auto: bool, _instant: bool, auto_fit_enabled: bool) {
        if auto && !auto_fit_enabled {
            return;
        }
        let cur = self.current_bounds_dip();
        let mon = monitor_for_dip_rect(cur);
        let wa = mon.work_dip;
        let max_h = (wa.height - MARGIN * 2).max(MIN_HEIGHT);
        let next_h = desired.clamp(MIN_HEIGHT, max_h);

        if (next_h - cur.height).abs() < 2 {
            return;
        }

        let anchor = self.vertical_anchor.get().unwrap_or_else(|| {
            let dist_top = cur.y - wa.y;
            let dist_bottom = (wa.y + wa.height) - (cur.y + cur.height);
            let chosen = if dist_bottom < dist_top {
                VerticalAnchor::Bottom
            } else {
                VerticalAnchor::Top
            };
            self.vertical_anchor.set(Some(chosen));
            chosen
        });

        let next_y = match anchor {
            VerticalAnchor::Bottom => cur.y + cur.height - next_h,
            VerticalAnchor::Top => cur.y,
        };

        let clamped_w = cur.width.clamp(MIN_WIDTH, (wa.width - MARGIN).max(MIN_WIDTH));
        let clamped_h = next_h.clamp(MIN_HEIGHT, (wa.height - MARGIN).max(MIN_HEIGHT));
        let clamped_x = cur.x.clamp(wa.x, (wa.x + wa.width - clamped_w).max(wa.x));
        let clamped_y = next_y.clamp(wa.y, (wa.y + wa.height - clamped_h).max(wa.y));
        let target = DipRect {
            x: clamped_x,
            y: clamped_y,
            width: clamped_w,
            height: clamped_h,
        };

        self.programmatic_resize_until_ms.set(self.now_ms() + 250);
        self.apply_bounds_dip_on_mon(target, &mon);
        let cb = Rc::clone(&self.on_bounds_changed);
        cb(target);
    }

    fn schedule_save_bounds(&self) {
        if self.footer_origin.get().is_some() || self.now_ms() < self.programmatic_resize_until_ms.get() {
            return;
        }
        unsafe {
            SetTimer(self.hwnd, TIMER_SAVE_BOUNDS, 350, null());
        }
    }

    fn handle_save_bounds_timer(&self) {
        unsafe {
            KillTimer(self.hwnd, TIMER_SAVE_BOUNDS);
        }
        if self.footer_origin.get().is_some() || self.now_ms() < self.programmatic_resize_until_ms.get() {
            return;
        }
        let bounds = self.current_bounds_dip();
        let cb = Rc::clone(&self.on_bounds_changed);
        cb(bounds);
    }

    fn keep_inside_work_area(&self) {
        if self.footer_origin.get().is_some() || self.now_ms() < self.programmatic_resize_until_ms.get() {
            return;
        }
        let cur = self.current_bounds_dip();
        let clamped = clamp_bounds_to_display(cur);
        let mon = monitor_for_dip_rect(clamped);
        let wa = mon.work_dip;
        let dist_top = clamped.y - wa.y;
        let dist_bottom = (wa.y + wa.height) - (clamped.y + clamped.height);
        self.vertical_anchor.set(Some(if dist_bottom < dist_top {
            VerticalAnchor::Bottom
        } else {
            VerticalAnchor::Top
        }));
        if clamped != cur {
            self.programmatic_resize_until_ms.set(self.now_ms() + 250);
            self.apply_bounds_dip_on_mon(clamped, &mon);
        }
        let cb = Rc::clone(&self.on_bounds_changed);
        cb(clamped);
    }

    fn ensure_on_screen(&self) {
        let cur = self.current_bounds_dip();
        if !is_bounds_visible(cur) {
            let safe = get_default_corner_bounds(cur.width, cur.height, "top-right");
            self.programmatic_resize_until_ms.set(self.now_ms() + 250);
            self.apply_bounds_dip(safe);
            let cb = Rc::clone(&self.on_bounds_changed);
            cb(safe);
        }
    }

    pub fn start_drag(&self) {
        unsafe {
            ReleaseCapture();
            SendMessageW(self.hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0);
        }
    }

    pub fn start_resize(&self, edge: &str) {
        let ht = match edge {
            "w" => HTLEFT,
            "e" => HTRIGHT,
            "n" => HTTOP,
            "nw" => HTTOPLEFT,
            "ne" => HTTOPRIGHT,
            "s" => HTBOTTOM,
            "sw" => HTBOTTOMLEFT,
            "se" => HTBOTTOMRIGHT,
            _ => return,
        };
        unsafe {
            ReleaseCapture();
            SendMessageW(self.hwnd, WM_NCLBUTTONDOWN, ht, 0);
        }
    }

    pub fn update_tray(&self, accent_hex: &str, tooltip: &str) {
        if let Some(tray) = self.tray.borrow_mut().as_mut() {
            tray.update(accent_hex, tooltip);
        }
    }

    pub fn show_balloon(&self, title: &str, content: &str) {
        if let Some(tray) = self.tray.borrow().as_ref() {
            tray.show_balloon(title, content);
        }
    }

    pub fn post_web_json(&self, json: &Json) {
        if let Some(wv) = self.webview.borrow().clone() {
            wv.borrow().post_json(json);
        }
    }

    pub fn recreate_webview(&self) {
        let old = self.webview.borrow_mut().take();
        if let Some(host) = old {
            host.borrow_mut().close();
        }
        if self.is_visible() && !self.is_quitting.get() && self.ensure_webview(true).is_none() {
            (self.on_webview_event)(WebViewEvent::StartupFailed);
        }
    }

    pub fn reload_webview(&self) {
        let current = self.webview.borrow().clone();
        if let Some(wv) = current {
            wv.borrow().reload();
        } else if self.is_visible() {
            let _ = self.ensure_webview(true);
        }
    }

    pub fn quit(&self) {
        if self.is_quitting.replace(true) {
            return;
        }
        self.cancel_idle_teardown();
        unsafe {
            KillTimer(self.hwnd, TIMER_SAVE_BOUNDS);
        }
        let cb = Rc::clone(&self.on_before_quit);
        cb();

        if let Some(wv) = self.webview.borrow_mut().take() {
            wv.borrow_mut().close();
        }
        let _ = self.tray.borrow_mut().take();

        unsafe {
            DestroyWindow(self.hwnd);
            PostQuitMessage(0);
        }
    }

    pub fn run_message_loop(&self) {
        run_message_loop();
    }
}

pub fn run_message_loop() {
    unsafe {
        let mut msg: Msg = zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---------------------------------------------------------------------------
// Win32 Window Procedure
// ---------------------------------------------------------------------------

fn upgrade_window(hwnd: isize) -> Option<Rc<RefCell<AppWindow>>> {
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if raw == 0 {
        return None;
    }
    let weak = unsafe { &*(raw as *const Weak<RefCell<AppWindow>>) };
    weak.upgrade()
}

unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    if msg == WM_NCCALCSIZE {
        // Remove the native non-client frame while retaining WS_THICKFRAME resize/shadow behavior.
        if wparam != 0 {
            return 0;
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    if msg == WM_APP_UI_TASK {
        if lparam != 0 {
            let task = Box::from_raw(lparam as *mut Box<dyn FnOnce() + Send + 'static>);
            task();
        }
        return 0;
    }

    if msg == WM_NCDESTROY {
        let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if raw != 0 {
            drop(Box::from_raw(raw as *mut Weak<RefCell<AppWindow>>));
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let tb_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if tb_msg != 0 && msg == tb_msg {
        if let Some(win_rc) = upgrade_window(hwnd) {
            if let Some(tray) = win_rc.borrow().tray.borrow_mut().as_mut() {
                tray.recreate();
            }
        }
        return 0;
    }

    match msg {
        WM_ERASEBKGND => {
            let hdc = wparam as isize;
            if hdc != 0 {
                let is_light = upgrade_window(hwnd)
                    .map(|w| w.borrow().is_light.get())
                    .unwrap_or(false);
                let color = if is_light {
                    LIGHT_BG_COLORREF
                } else {
                    DARK_BG_COLORREF
                };
                let mut rc = Rect::default();
                GetClientRect(hwnd, &mut rc);
                let brush = CreateSolidBrush(color);
                if brush != 0 {
                    FillRect(hdc, &rc, brush);
                    DeleteObject(brush);
                }
            }
            1
        }
        WM_GETMINMAXINFO => {
            if lparam != 0 {
                let mmi = &mut *(lparam as *mut MinMaxInfo);
                let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let scale = monitor_scale(hmon);
                mmi.pt_min_track_size.x = ((MIN_WIDTH as f64) * scale).round() as i32;
                mmi.pt_min_track_size.y = ((MIN_HEIGHT as f64) * scale).round() as i32;
            }
            0
        }
        WM_SIZE => {
            if let Some(win_rc) = upgrade_window(hwnd) {
                let w = (lparam & 0xFFFF) as i16 as i32;
                let h = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                if wparam == SIZE_MINIMIZED {
                    let wv = win_rc.borrow().webview.borrow().clone();
                    if let Some(wv) = wv {
                        wv.borrow().suspend();
                    }
                    win_rc.borrow().schedule_idle_teardown();
                    win_rc.borrow().notify_visibility(false);
                } else {
                    if IsWindowVisible(hwnd) != 0 {
                        win_rc.borrow().cancel_idle_teardown();
                        let wv = win_rc.borrow().webview.borrow().clone();
                        if let Some(wv) = wv {
                            if wv.borrow().is_suspended() {
                                wv.borrow().resume();
                            }
                            wv.borrow().set_bounds(w, h);
                        } else {
                            let _ = win_rc.borrow().ensure_webview(true);
                        }
                        win_rc.borrow().notify_visibility(true);
                    } else {
                        let wv = win_rc.borrow().webview.borrow().clone();
                        if let Some(wv) = wv {
                            wv.borrow().set_bounds(w, h);
                        }
                    }
                    win_rc.borrow().schedule_save_bounds();
                }
            }
            0
        }
        WM_MOVE => {
            if let Some(win_rc) = upgrade_window(hwnd) {
                let wv = win_rc.borrow().webview.borrow().clone();
                if let Some(wv) = wv {
                    wv.borrow().notify_parent_window_position_changed();
                }
                win_rc.borrow().schedule_save_bounds();
            }
            0
        }
        WM_SHOWWINDOW => {
            if let Some(win_rc) = upgrade_window(hwnd) {
                let visible = wparam != 0;
                if visible {
                    win_rc.borrow().cancel_idle_teardown();
                    let wv = win_rc.borrow().webview.borrow().clone();
                    if let Some(wv) = wv {
                        if wv.borrow().is_suspended() {
                            wv.borrow().resume();
                        }
                    } else {
                        let _ = win_rc.borrow().ensure_webview(true);
                    }
                } else {
                    let wv = win_rc.borrow().webview.borrow().clone();
                    if let Some(wv) = wv {
                        wv.borrow().suspend();
                    }
                    win_rc.borrow().schedule_idle_teardown();
                }
                win_rc.borrow().notify_visibility(visible);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ENTERSIZEMOVE => 0,
        WM_EXITSIZEMOVE => {
            if let Some(win_rc) = upgrade_window(hwnd) {
                win_rc.borrow().keep_inside_work_area();
            }
            0
        }
        WM_DPICHANGED => {
            if lparam != 0 {
                let suggested = &*(lparam as *const Rect);
                SetWindowPos(
                    hwnd,
                    0,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            0
        }
        WM_DISPLAYCHANGE => {
            if let Some(win_rc) = upgrade_window(hwnd) {
                win_rc.borrow().ensure_on_screen();
            }
            0
        }
        WM_TIMER => {
            if let Some(win_rc) = upgrade_window(hwnd) {
                if wparam == TIMER_SAVE_BOUNDS {
                    win_rc.borrow().handle_save_bounds_timer();
                } else if wparam == TIMER_IDLE_TEARDOWN {
                    win_rc.borrow().handle_idle_teardown_timer();
                }
            }
            0
        }
        WM_APP_TRAY => {
            let ev = (lparam as u32) & 0xFFFF;
            if let Some(win_rc) = upgrade_window(hwnd) {
                match ev {
                    WM_LBUTTONUP => {
                        let cb = Rc::clone(&win_rc.borrow().on_tray_command);
                        cb(TrayCommand::ToggleWindow);
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        let query_cb = Rc::clone(&win_rc.borrow().on_query_tray_state);
                        let state = query_cb();
                        let selected = show_tray_context_menu(hwnd, &state);
                        if let Some(cmd) = selected {
                            let cb = Rc::clone(&win_rc.borrow().on_tray_command);
                            cb(cmd);
                        }
                    }
                    NIN_BALLOONUSERCLICK => {
                        let cb = Rc::clone(&win_rc.borrow().on_balloon_click);
                        cb();
                    }
                    _ => {}
                }
            }
            0
        }
        WM_APP_ACTIVATE => {
            if let Some(win_rc) = upgrade_window(hwnd) {
                win_rc.borrow().show_and_focus();
            }
            0
        }
        WM_CLOSE => {
            if let Some(win_rc) = upgrade_window(hwnd) {
                if !win_rc.borrow().is_quitting.get() {
                    win_rc.borrow().hide();
                    return 0;
                }
            }
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            if let Some(win_rc) = upgrade_window(hwnd) {
                if win_rc.borrow().is_quitting.get() {
                    PostQuitMessage(0);
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
