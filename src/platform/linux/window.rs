//! Linux native GTK3 + WebKit2GTK + AppIndicator3 Rust FFI wrapper.

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::ptr::null;
use std::rc::Rc;

use crate::json::Json;
use crate::platform::icon::{encode_rgba_png, render_glass_burn_rgba};
use crate::platform::preload::build_preload_script;
use crate::platform::window::{
    DipRect, TrayCommand, TrayMenuState, WebViewEvent, WindowCallbacks, DEFAULT_HEIGHT,
    DEFAULT_WIDTH,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct UWDipRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl From<DipRect> for UWDipRect {
    fn from(r: DipRect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    }
}

impl From<UWDipRect> for DipRect {
    fn from(r: UWDipRect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    }
}

#[repr(C)]
struct UWTrayMenuQuery {
    window_visible: bool,
    pinned: bool,
    updater_status: *const c_char,
    latest_version: *const c_char,
    can_auto_update: bool,
}

#[repr(C)]
struct UWLinuxCallbacks {
    ctx: *mut c_void,
    on_web_message: extern "C" fn(*mut c_void, *const c_char),
    on_ready: extern "C" fn(*mut c_void),
    on_process_failed: extern "C" fn(*mut c_void, i32),
    on_tray_command: extern "C" fn(*mut c_void, i32),
    on_bounds_changed: extern "C" fn(*mut c_void, UWDipRect),
    on_visibility_changed: extern "C" fn(*mut c_void, bool),
    on_query_tray_state: extern "C" fn(*mut c_void, *mut UWTrayMenuQuery),
    on_before_quit: extern "C" fn(*mut c_void),
}

extern "C" {
    fn uw_linux_clamp_bounds(b: UWDipRect) -> UWDipRect;
    fn uw_linux_is_bounds_visible(b: UWDipRect) -> bool;
    fn uw_linux_default_corner_bounds(width: i32, height: i32, corner: *const c_char) -> UWDipRect;
    fn uw_linux_create_window(
        bounds: UWDipRect,
        pinned: bool,
        opacity: f64,
        is_light: bool,
        devtools: bool,
        preload_js: *const c_char,
        initial_icon_rgba: *const u8,
        icon_px_size: i32,
        initial_tray_png_path: *const c_char,
        callbacks: UWLinuxCallbacks,
    ) -> *mut c_void;
    fn uw_linux_post_ui_task(task_ptr: *mut c_void);
    fn uw_linux_show_and_focus(handle: *mut c_void);
    fn uw_linux_hide(handle: *mut c_void);
    fn uw_linux_is_visible(handle: *mut c_void) -> bool;
    fn uw_linux_set_pinned(handle: *mut c_void, pinned: bool);
    fn uw_linux_set_opacity(handle: *mut c_void, opacity: f64);
    fn uw_linux_set_theme_bg(handle: *mut c_void, is_light: bool);
    fn uw_linux_snap_corner(handle: *mut c_void, corner: *const c_char);
    fn uw_linux_fit_height(
        handle: *mut c_void,
        desired: i32,
        is_auto: bool,
        instant: bool,
        auto_fit_enabled: bool,
    );
    fn uw_linux_start_drag(handle: *mut c_void);
    fn uw_linux_start_resize(handle: *mut c_void, edge: *const c_char);
    fn uw_linux_update_tray(
        handle: *mut c_void,
        rgba: *const u8,
        px_size: i32,
        png_path: *const c_char,
        tooltip: *const c_char,
    );
    fn uw_linux_post_web_json(handle: *mut c_void, json_str: *const c_char);
    fn uw_linux_reload_webview(handle: *mut c_void);
    fn uw_linux_quit(handle: *mut c_void);
    fn uw_linux_run_loop();
    fn uw_linux_show_error_box(title: *const c_char, text: *const c_char);
}

#[no_mangle]
pub extern "C" fn uw_rust_get_asset(
    path: *const c_char,
    out_mime: *mut *const c_char,
    out_data: *mut *const u8,
    out_len: *mut usize,
) -> bool {
    if path.is_null() || out_mime.is_null() || out_data.is_null() || out_len.is_null() {
        return false;
    }
    let path_str = unsafe { CStr::from_ptr(path).to_string_lossy() };
    let Some((mime, bytes)) = crate::assets::get_asset(&path_str) else {
        return false;
    };
    let mime_c: &'static [u8] = match mime {
        "text/html; charset=utf-8" => b"text/html; charset=utf-8\0",
        "text/css; charset=utf-8" => b"text/css; charset=utf-8\0",
        "application/javascript; charset=utf-8" => b"application/javascript; charset=utf-8\0",
        "image/svg+xml" => b"image/svg+xml\0",
        "font/woff2" => b"font/woff2\0",
        "image/png" => b"image/png\0",
        "image/x-icon" => b"image/x-icon\0",
        "application/json; charset=utf-8" => b"application/json; charset=utf-8\0",
        _ => b"text/plain; charset=utf-8\0",
    };
    unsafe {
        *out_mime = mime_c.as_ptr() as *const c_char;
        *out_data = bytes.as_ptr();
        *out_len = bytes.len();
    }
    true
}

#[no_mangle]
pub extern "C" fn uw_rust_run_ui_task(task_ptr: *mut c_void) {
    if task_ptr.is_null() {
        return;
    }
    let boxed: Box<Box<dyn FnOnce() + Send + 'static>> =
        unsafe { Box::from_raw(task_ptr as *mut Box<dyn FnOnce() + Send + 'static>) };
    boxed();
}

struct CallbackBox {
    callbacks: WindowCallbacks,
    last_status_c: RefCell<CString>,
    last_ver_c: RefCell<Option<CString>>,
}

extern "C" fn cb_web_message(ctx: *mut c_void, json_str: *const c_char) {
    if ctx.is_null() || json_str.is_null() {
        return;
    }
    let holder = unsafe { &*(ctx as *const CallbackBox) };
    let raw = unsafe { CStr::from_ptr(json_str).to_string_lossy() };
    let Ok(msg) = Json::parse(&raw) else {
        return;
    };
    match msg.get_str("type") {
        Some("invoke") => {
            let id = msg.get_f64("id").map(|n| n as u64).unwrap_or(0);
            let channel = msg.get_str("channel").unwrap_or("").to_string();
            let args = msg.get("args").cloned().unwrap_or(Json::Null);
            (holder.callbacks.on_webview_event)(WebViewEvent::Invoke { id, channel, args });
        }
        Some("native") => match msg.get_str("action") {
            Some("start-drag") => {
                (holder.callbacks.on_webview_event)(WebViewEvent::StartDrag);
            }
            Some("start-resize") => {
                let edge = msg.get_str("edge").unwrap_or("").to_string();
                (holder.callbacks.on_webview_event)(WebViewEvent::StartResize(edge));
            }
            _ => {}
        },
        _ => {}
    }
}

extern "C" fn cb_ready(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let holder = unsafe { &*(ctx as *const CallbackBox) };
    (holder.callbacks.on_webview_event)(WebViewEvent::Ready);
}

extern "C" fn cb_process_failed(ctx: *mut c_void, kind: i32) {
    if ctx.is_null() {
        return;
    }
    let holder = unsafe { &*(ctx as *const CallbackBox) };
    (holder.callbacks.on_webview_event)(WebViewEvent::ProcessFailed(kind));
}

extern "C" fn cb_tray_command(ctx: *mut c_void, cmd_id: i32) {
    if ctx.is_null() {
        return;
    }
    let holder = unsafe { &*(ctx as *const CallbackBox) };
    let cmd = match cmd_id {
        1 => TrayCommand::ToggleWindow,
        2 => TrayCommand::TogglePin,
        3 => TrayCommand::SnapCorner("top-right"),
        4 => TrayCommand::SnapCorner("bottom-right"),
        5 => TrayCommand::SnapCorner("top-left"),
        6 => TrayCommand::SnapCorner("bottom-left"),
        7 => TrayCommand::RefreshNow,
        8 => TrayCommand::DiscoverAcp,
        9 => TrayCommand::UpdateAction,
        10 => TrayCommand::CheckUpdates,
        11 => TrayCommand::Quit,
        _ => return,
    };
    (holder.callbacks.on_tray_command)(cmd);
}

extern "C" fn cb_bounds_changed(ctx: *mut c_void, rect: UWDipRect) {
    if ctx.is_null() {
        return;
    }
    let holder = unsafe { &*(ctx as *const CallbackBox) };
    (holder.callbacks.on_bounds_changed)(rect.into());
}

extern "C" fn cb_visibility_changed(ctx: *mut c_void, visible: bool) {
    if ctx.is_null() {
        return;
    }
    let holder = unsafe { &*(ctx as *const CallbackBox) };
    (holder.callbacks.on_visibility_changed)(visible);
}

extern "C" fn cb_query_tray_state(ctx: *mut c_void, out_state: *mut UWTrayMenuQuery) {
    if ctx.is_null() || out_state.is_null() {
        return;
    }
    let holder = unsafe { &*(ctx as *const CallbackBox) };
    let st: TrayMenuState = (holder.callbacks.on_query_tray_state)();
    let status_c = CString::new(st.updater_status).unwrap_or_else(|_| CString::new("idle").unwrap());
    let ver_c = st.latest_version.and_then(|v| CString::new(v).ok());
    *holder.last_status_c.borrow_mut() = status_c;
    *holder.last_ver_c.borrow_mut() = ver_c;

    let status_ptr = holder.last_status_c.borrow().as_ptr();
    let ver_ptr = holder
        .last_ver_c
        .borrow()
        .as_ref()
        .map(|s| s.as_ptr())
        .unwrap_or(null());

    unsafe {
        (*out_state).window_visible = st.window_visible;
        (*out_state).pinned = st.pinned;
        (*out_state).updater_status = status_ptr;
        (*out_state).latest_version = ver_ptr;
        (*out_state).can_auto_update = st.can_auto_update;
    }
}

extern "C" fn cb_before_quit(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let holder = unsafe { &*(ctx as *const CallbackBox) };
    (holder.callbacks.on_before_quit)();
}

fn write_tray_png(rgba: &[u8], size: u32, gen: u64) -> Option<PathBuf> {
    let dir = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("usage-watch-tray-{}-{}.png", std::process::id(), gen));
    let png = encode_rgba_png(rgba, size, size);
    fs::write(&path, png).ok()?;
    Some(path)
}

pub fn get_window_bounds_for_config(saved: Option<DipRect>) -> DipRect {
    if let Some(b) = saved {
        if unsafe { uw_linux_is_bounds_visible(b.into()) } {
            return unsafe { uw_linux_clamp_bounds(b.into()) }.into();
        }
    }
    let c_corner = CString::new("top-right").unwrap();
    unsafe { uw_linux_default_corner_bounds(DEFAULT_WIDTH, DEFAULT_HEIGHT, c_corner.as_ptr()) }
        .into()
}

pub fn post_ui_task(_hwnd: isize, f: impl FnOnce() + Send + 'static) {
    let boxed: Box<Box<dyn FnOnce() + Send + 'static>> = Box::new(Box::new(f));
    let raw = Box::into_raw(boxed) as *mut c_void;
    unsafe {
        uw_linux_post_ui_task(raw);
    }
}

pub fn show_error_box(title: &str, text: &str) {
    let t = CString::new(title).unwrap_or_else(|_| CString::new("Usage Watch").unwrap());
    let m = CString::new(text).unwrap_or_else(|_| CString::new("").unwrap());
    unsafe {
        uw_linux_show_error_box(t.as_ptr(), m.as_ptr());
    }
}

pub struct AppWindow {
    handle: *mut c_void,
    _cb_box: *mut CallbackBox,
    last_accent: RefCell<String>,
    last_tooltip: RefCell<String>,
    tray_gen: Cell<u64>,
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
        let cb_box = Box::into_raw(Box::new(CallbackBox {
            callbacks,
            last_status_c: RefCell::new(CString::new("idle").unwrap()),
            last_ver_c: RefCell::new(None),
        }));
        let native_cbs = UWLinuxCallbacks {
            ctx: cb_box as *mut c_void,
            on_web_message: cb_web_message,
            on_ready: cb_ready,
            on_process_failed: cb_process_failed,
            on_tray_command: cb_tray_command,
            on_bounds_changed: cb_bounds_changed,
            on_visibility_changed: cb_visibility_changed,
            on_query_tray_state: cb_query_tray_state,
            on_before_quit: cb_before_quit,
        };
        let preload = CString::new(build_preload_script())
            .map_err(|_| "Preload script contains NUL".to_string())?;
        let icon_rgba = render_glass_burn_rgba("#70EBC0", 48);
        let png_path = write_tray_png(&icon_rgba, 48, 0);
        let png_c = png_path
            .as_ref()
            .and_then(|p| CString::new(p.to_string_lossy().as_bytes()).ok());
        let png_ptr = png_c.as_ref().map(|c| c.as_ptr()).unwrap_or(null());

        let handle = unsafe {
            uw_linux_create_window(
                bounds.into(),
                pinned,
                opacity,
                is_light,
                devtools,
                preload.as_ptr(),
                icon_rgba.as_ptr(),
                48,
                png_ptr,
                native_cbs,
            )
        };
        if handle.is_null() {
            unsafe { drop(Box::from_raw(cb_box)) };
            return Err("Failed to initialize Linux GTK3/WebKit2GTK window".to_string());
        }
        Ok(Rc::new(RefCell::new(AppWindow {
            handle,
            _cb_box: cb_box,
            last_accent: RefCell::new("#70EBC0".to_string()),
            last_tooltip: RefCell::new("Usage Watch".to_string()),
            tray_gen: Cell::new(0),
        })))
    }

    pub fn hwnd(&self) -> isize {
        self.handle as isize
    }

    pub fn show_and_focus(&self) {
        unsafe { uw_linux_show_and_focus(self.handle) };
    }

    pub fn hide(&self) {
        unsafe { uw_linux_hide(self.handle) };
    }

    pub fn is_visible(&self) -> bool {
        unsafe { uw_linux_is_visible(self.handle) }
    }

    pub fn set_always_on_top(&self, pinned: bool) {
        unsafe { uw_linux_set_pinned(self.handle, pinned) };
    }

    pub fn set_opacity(&self, opacity: f64) {
        unsafe { uw_linux_set_opacity(self.handle, opacity) };
    }

    pub fn set_theme_bg(&self, is_light: bool) {
        unsafe { uw_linux_set_theme_bg(self.handle, is_light) };
    }

    pub fn snap_to_corner(&self, corner: &str) {
        if let Ok(c) = CString::new(corner) {
            unsafe { uw_linux_snap_corner(self.handle, c.as_ptr()) };
        }
    }

    pub fn fit_to_height(&self, desired: i32, auto: bool, instant: bool, auto_fit_enabled: bool) {
        unsafe { uw_linux_fit_height(self.handle, desired, auto, instant, auto_fit_enabled) };
    }

    pub fn start_drag(&self) {
        unsafe { uw_linux_start_drag(self.handle) };
    }

    pub fn start_resize(&self, edge: &str) {
        if let Ok(c) = CString::new(edge) {
            unsafe { uw_linux_start_resize(self.handle, c.as_ptr()) };
        }
    }

    pub fn update_tray(&self, accent_hex: &str, tooltip: &str) {
        let accent_changed = !self.last_accent.borrow().eq_ignore_ascii_case(accent_hex);
        let tip_changed = *self.last_tooltip.borrow() != tooltip;
        if !accent_changed && !tip_changed {
            return;
        }
        let (rgba_opt, png_c_opt) = if accent_changed {
            *self.last_accent.borrow_mut() = accent_hex.to_string();
            let gen = self.tray_gen.get().wrapping_add(1);
            self.tray_gen.set(gen);
            let buf = render_glass_burn_rgba(accent_hex, 48);
            let path_c = write_tray_png(&buf, 48, gen)
                .and_then(|p| CString::new(p.to_string_lossy().as_bytes()).ok());
            (Some(buf), path_c)
        } else {
            (None, None)
        };
        if tip_changed {
            *self.last_tooltip.borrow_mut() = tooltip.to_string();
        }
        let tip_c = CString::new(tooltip).unwrap_or_else(|_| CString::new("Usage Watch").unwrap());
        let (rgba_ptr, px) = match rgba_opt {
            Some(ref b) => (b.as_ptr(), 48),
            None => (null(), 0),
        };
        let png_ptr = png_c_opt.as_ref().map(|c| c.as_ptr()).unwrap_or(null());
        unsafe { uw_linux_update_tray(self.handle, rgba_ptr, px, png_ptr, tip_c.as_ptr()) };
    }

    pub fn show_balloon(&self, title: &str, content: &str) {
        let _ = Command::new("notify-send")
            .args(["-a", "Usage Watch", title, content])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    pub fn post_web_json(&self, json: &Json) {
        if let Ok(c) = CString::new(json.to_string_compact()) {
            unsafe { uw_linux_post_web_json(self.handle, c.as_ptr()) };
        }
    }

    pub fn reload_webview(&self) {
        unsafe { uw_linux_reload_webview(self.handle) };
    }

    pub fn quit(&self) {
        unsafe { uw_linux_quit(self.handle) };
    }

    pub fn run_message_loop(&self) {
        unsafe { uw_linux_run_loop() };
    }
}
