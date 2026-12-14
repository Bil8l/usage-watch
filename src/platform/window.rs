//! Unified window, tray, and webview types + OS-specific `AppWindow` re-exports.

#[cfg(windows)]
pub use crate::win32::tray::{TrayCommand, TrayMenuState};
#[cfg(windows)]
pub use crate::win32::webview::WebViewEvent;
#[cfg(windows)]
pub use crate::win32::window::{
    get_window_bounds_for_config, post_ui_task, AppWindow, DipRect, WindowCallbacks,
    DEFAULT_HEIGHT, DEFAULT_WIDTH, MARGIN, MIN_HEIGHT, MIN_WIDTH, WINDOW_CLASS_NAME,
    WM_APP_ACTIVATE,
};

#[cfg(windows)]
pub fn show_error_box(title: &str, text: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, u_type: u32) -> i32;
    }
    let t = crate::win32::process::to_wide(title);
    let m = crate::win32::process::to_wide(text);
    unsafe {
        MessageBoxW(0, m.as_ptr(), t.as_ptr(), 0x10); // MB_ICONERROR
    }
}

#[cfg(not(windows))]
mod unix_types {
    use crate::json::Json;

    pub const DEFAULT_WIDTH: i32 = 344;
    pub const DEFAULT_HEIGHT: i32 = 380;
    pub const MIN_WIDTH: i32 = 240;
    pub const MIN_HEIGHT: i32 = 96;
    pub const MARGIN: i32 = 14;
    pub const WINDOW_CLASS_NAME: &str = "UsageWatchMainWindow";
    pub const WM_APP_ACTIVATE: u32 = 0x8003;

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

    pub struct TrayMenuState {
        pub window_visible: bool,
        pub pinned: bool,
        pub updater_status: String,
        pub latest_version: Option<String>,
        pub can_auto_update: bool,
        pub release_url: String,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum TrayCommand {
        ToggleWindow,
        TogglePin,
        SnapCorner(&'static str),
        RefreshNow,
        DiscoverAcp,
        UpdateAction,
        CheckUpdates,
        Quit,
    }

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

    pub struct WindowCallbacks {
        pub on_webview_event: Box<dyn Fn(WebViewEvent)>,
        pub on_tray_command: Box<dyn Fn(TrayCommand)>,
        pub on_balloon_click: Box<dyn Fn()>,
        pub on_bounds_changed: Box<dyn Fn(DipRect)>,
        pub on_visibility_changed: Box<dyn Fn(bool)>,
        pub on_query_tray_state: Box<dyn Fn() -> TrayMenuState>,
        pub on_before_quit: Box<dyn Fn()>,
    }
}

#[cfg(not(windows))]
pub use unix_types::{
    DipRect, TrayCommand, TrayMenuState, WebViewEvent, WindowCallbacks, DEFAULT_HEIGHT,
    DEFAULT_WIDTH, MARGIN, MIN_HEIGHT, MIN_WIDTH, WINDOW_CLASS_NAME, WM_APP_ACTIVATE,
};

#[cfg(target_os = "macos")]
pub use crate::platform::macos::window::{
    get_window_bounds_for_config, post_ui_task, show_error_box, AppWindow,
};

#[cfg(target_os = "linux")]
pub use crate::platform::linux::window::{
    get_window_bounds_for_config, post_ui_task, show_error_box, AppWindow,
};
