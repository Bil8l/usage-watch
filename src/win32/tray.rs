use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use crate::win32::process::to_wide;

const BI_RGB: u32 = 0;
const DIB_RGB_COLORS: u32 = 0;
const SM_CXSMICON: i32 = 49;

const NIM_ADD: u32 = 0x0000_0000;
const NIM_MODIFY: u32 = 0x0000_0001;
const NIM_DELETE: u32 = 0x0000_0002;

const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;
const NIF_INFO: u32 = 0x0000_0010;

const NIIF_NOSOUND: u32 = 0x0000_0010;

const MF_STRING: u32 = 0x0000_0000;
const MF_UNCHECKED: u32 = 0x0000_0000;
const MF_CHECKED: u32 = 0x0000_0008;
const MF_POPUP: u32 = 0x0000_0010;
const MF_SEPARATOR: u32 = 0x0000_0800;
const MF_GRAYED: u32 = 0x0000_0001;
const MF_DISABLED: u32 = 0x0000_0002;

const TPM_RIGHTBUTTON: u32 = 0x0002;
const TPM_NONOTIFY: u32 = 0x0080;
const TPM_RETURNCMD: u32 = 0x0100;

const WM_NULL: u32 = 0x0000;

const TRAY_UID: u32 = 1;

const CMD_TOGGLE_WINDOW: u32 = 1001;
const CMD_TOGGLE_PIN: u32 = 1002;
const CMD_SNAP_TOP_RIGHT: u32 = 1003;
const CMD_SNAP_BOTTOM_RIGHT: u32 = 1004;
const CMD_SNAP_TOP_LEFT: u32 = 1005;
const CMD_SNAP_BOTTOM_LEFT: u32 = 1006;
const CMD_REFRESH_NOW: u32 = 1007;
const CMD_DISCOVER_ACP: u32 = 1008;
const CMD_UPDATE_ACTION: u32 = 1009;
const CMD_CHECK_UPDATES: u32 = 1010;
const CMD_QUIT: u32 = 1011;

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    bmi_header: BitmapInfoHeader,
    bmi_colors: [u32; 1],
}

#[repr(C)]
struct IconInfo {
    f_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    hbm_mask: isize,
    hbm_color: isize,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    hwnd: isize,
    u_id: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: isize,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_timeout_or_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: Guid,
    h_balloon_icon: isize,
}

#[link(name = "user32")]
extern "system" {
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn CreateIconIndirect(piconinfo: *const IconInfo) -> isize;
    fn DestroyIcon(hicon: isize) -> i32;
    fn CreatePopupMenu() -> isize;
    fn AppendMenuW(hmenu: isize, uflags: u32, uid_new_item: usize, lp_new_item: *const u16) -> i32;
    fn DestroyMenu(hmenu: isize) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn GetCursorPos(lppoint: *mut Point) -> i32;
    fn TrackPopupMenuEx(
        hmenu: isize,
        uflags: u32,
        x: i32,
        y: i32,
        hwnd: isize,
        lptpm: *mut c_void,
    ) -> i32;
    fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateDIBSection(
        hdc: isize,
        pbmi: *const BitmapInfo,
        usage: u32,
        ppv_bits: *mut *mut c_void,
        hsection: isize,
        offset: u32,
    ) -> isize;
    fn CreateBitmap(
        nwidth: i32,
        nheight: i32,
        nplanes: u32,
        nbitcount: u32,
        lpbits: *const c_void,
    ) -> isize;
    fn DeleteObject(ho: isize) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
}

fn parse_accent_hex(accent_hex: &str) -> [f64; 3] {
    let hex = accent_hex.trim().strip_prefix('#').unwrap_or(accent_hex.trim());
    if hex.len() >= 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&hex[0..2], 16),
            u8::from_str_radix(&hex[2..4], 16),
            u8::from_str_radix(&hex[4..6], 16),
        ) {
            return [r as f64, g as f64, b as f64];
        }
    }
    [0x70 as f64, 0xEB as f64, 0xC0 as f64]
}

fn copy_utf16_fixed<const N: usize>(dst: &mut [u16; N], s: &str) {
    dst.fill(0);
    if N <= 1 {
        return;
    }
    let max_units = N - 1;
    let mut written = 0usize;
    let mut buf = [0u16; 2];
    for ch in s.chars() {
        let encoded = ch.encode_utf16(&mut buf);
        if written + encoded.len() > max_units {
            break;
        }
        for &u in encoded.iter() {
            dst[written] = u;
            written += 1;
        }
    }
    dst[written] = 0;
}

/// Renders the Glass Burn icon into a 32-bit BGRA top-down DIB HICON for the system tray.
/// Uses the signature Cyan / Amber / Mint burn-track bars in healthy state, and shifts the
/// center highlight toward `accent_hex` when usage drops into warning/critical thresholds.
pub fn create_tray_hicon(accent_hex: &str, size: i32) -> isize {
    let size = size.clamp(16, 128);
    let accent = parse_accent_hex(accent_hex);
    let is_alert = accent[0] > 180.0; // amber/red warning/critical tints

    // Coordinates in 256x256 icon space matching assets/icon.svg (Glass Burn).
    // (x1, y1, x2, y2, fill_frac, half_width, bot_rgb, top_rgb)
    let center_bot = if is_alert {
        [accent[0] * 0.82, accent[1] * 0.58, accent[2] * 0.52]
    } else {
        [234.0, 88.0, 12.0]
    };
    let center_top = if is_alert {
        accent
    } else {
        [254.0, 240.0, 138.0]
    };
    let bars: [(f64, f64, f64, f64, f64, f64, [f64; 3], [f64; 3]); 3] = [
        (66.0, 194.0, 92.0, 86.0, 0.48, 13.0, [2.0, 132.0, 199.0], [125.0, 211.0, 252.0]),
        (116.0, 194.0, 146.0, 62.0, 0.76, 14.0, center_bot, center_top),
        (168.0, 194.0, 194.0, 86.0, 0.64, 13.0, [5.0, 150.0, 105.0], [110.0, 231.0, 183.0]),
    ];
    let scale = (size as f64) / 256.0;
    let aa = (1.0 / scale).max(1.0);

    unsafe {
        let hdc = GetDC(0);
        let bmi = BitmapInfo {
            bmi_header: BitmapInfoHeader {
                bi_size: size_of::<BitmapInfoHeader>() as u32,
                bi_width: size,
                bi_height: -size, // top-down 32-bit BGRA DIB
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                bi_size_image: (size * size * 4) as u32,
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0,
                bi_clr_important: 0,
            },
            bmi_colors: [0],
        };

        let mut bits_ptr: *mut c_void = null_mut();
        let hbm_color = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, 0, 0);
        if hbm_color == 0 || bits_ptr.is_null() {
            if hbm_color != 0 {
                DeleteObject(hbm_color);
            }
            if hdc != 0 {
                ReleaseDC(0, hdc);
            }
            return 0;
        }

        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (size * size * 4) as usize);

        // 1bpp AND mask (DWORD-aligned stride per scanline, bit=1 where fully transparent).
        let mask_stride = (((size + 15) / 16) * 2) as usize;
        let mut mask_bits = vec![0u8; mask_stride * (size as usize)];

        for y in 0..size {
            for x in 0..size {
                let px = (x as f64 + 0.5) / scale;
                let py = (y as f64 + 0.5) / scale;

                // Rounded squircle SDF: rect x=4..252, y=4..252, rx=56
                let qx = (px - 128.0).abs() - 68.0;
                let qy = (py - 128.0).abs() - 68.0;
                let sdf = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - 56.0;
                let alpha = ((-sdf) / aa + 0.5).clamp(0.0, 1.0);

                let a = (255.0 * alpha).round().clamp(0.0, 255.0) as u8;
                let idx = ((y * size + x) * 4) as usize;
                if a == 0 {
                    pixels[idx] = 0;
                    pixels[idx + 1] = 0;
                    pixels[idx + 2] = 0;
                    pixels[idx + 3] = 0;
                    let byte_idx = (y as usize) * mask_stride + ((x as usize) >> 3);
                    let bit = 0x80u8 >> ((x as usize) & 7);
                    mask_bits[byte_idx] |= bit;
                    continue;
                }

                // Obsidian-sapphire diagonal gradient background (#162038 -> #07090F)
                let bg_t = ((px + py) / 512.0).clamp(0.0, 1.0);
                let mut rgb = [
                    22.0 + bg_t * (7.0 - 22.0),
                    32.0 + bg_t * (9.0 - 32.0),
                    56.0 + bg_t * (15.0 - 56.0),
                ];

                // Subtle diagonal glass shimmer in upper-left half
                let shim_line = py + px * 0.45;
                if shim_line < 210.0 {
                    let s = ((1.0 - (px + py) / 360.0).clamp(0.0, 1.0)) * 0.11;
                    for c in 0..3 {
                        rgb[c] += (255.0 - rgb[c]) * s;
                    }
                }

                // Fine specular inner rim highlight
                let rim_dist = (sdf + 2.5).abs();
                if rim_dist < aa * 1.4 {
                    let rim_cov = (1.0 - rim_dist / (aa * 1.4)).clamp(0.0, 1.0);
                    let rim_op = 0.08 + 0.24 * (1.0 - ((px + py) / 512.0 - 0.5).abs() * 2.0).max(0.0).powi(2);
                    let k = rim_cov * (0.28 - rim_op * 0.5);
                    for c in 0..3 {
                        rgb[c] += (255.0 - rgb[c]) * k;
                    }
                }

                // 3 recessed glass burn tracks + vivid filled segments
                for &(x1, y1, x2, y2, frac, hw, bot_col, top_col) in &bars {
                    let dx = x2 - x1;
                    let dy = y2 - y1;
                    let len2 = dx * dx + dy * dy;
                    let t_full = (((px - x1) * dx + (py - y1) * dy) / len2).clamp(0.0, 1.0);
                    let d_full = (px - x1 - t_full * dx).hypot(py - y1 - t_full * dy);
                    let track_cov = ((hw - d_full) / aa + 0.5).clamp(0.0, 1.0);
                    if track_cov > 0.0 {
                        let k = track_cov * 0.16;
                        for c in 0..3 {
                            rgb[c] += (255.0 - rgb[c]) * k;
                        }
                    }

                    let fx = x1 + dx * frac;
                    let fy = y1 + dy * frac;
                    let fdx = fx - x1;
                    let fdy = fy - y1;
                    let flen2 = fdx * fdx + fdy * fdy;
                    let t_fill = (((px - x1) * fdx + (py - y1) * fdy) / flen2).clamp(0.0, 1.0);
                    let d_fill = (px - x1 - t_fill * fdx).hypot(py - y1 - t_fill * fdy);
                    let fill_cov = ((hw - d_fill) / aa + 0.5).clamp(0.0, 1.0);
                    if fill_cov > 0.0 {
                        for c in 0..3 {
                            let bar_c = bot_col[c] + t_fill * (top_col[c] - bot_col[c]);
                            rgb[c] = rgb[c] + fill_cov * (bar_c - rgb[c]);
                        }
                    }
                }

                pixels[idx] = rgb[2].round().clamp(0.0, 255.0) as u8;
                pixels[idx + 1] = rgb[1].round().clamp(0.0, 255.0) as u8;
                pixels[idx + 2] = rgb[0].round().clamp(0.0, 255.0) as u8;
                pixels[idx + 3] = a;
            }
        }

        let hbm_mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr() as *const c_void);
        let icon_info = IconInfo {
            f_icon: 1,
            x_hotspot: 0,
            y_hotspot: 0,
            hbm_mask,
            hbm_color,
        };
        let hicon = CreateIconIndirect(&icon_info);

        if hbm_mask != 0 {
            DeleteObject(hbm_mask);
        }
        DeleteObject(hbm_color);
        if hdc != 0 {
            ReleaseDC(0, hdc);
        }

        hicon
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

pub struct TrayIcon {
    hwnd: isize,
    callback_msg: u32,
    hicon: isize,
    last_accent: String,
    last_tooltip: String,
    added: bool,
}

impl TrayIcon {
    pub fn new(hwnd: isize, callback_msg: u32) -> Self {
        let icon_size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
        let initial_accent = "#70EBC0";
        let initial_tip = "Usage Watch";
        let hicon = create_tray_hicon(initial_accent, icon_size);

        let mut this = Self {
            hwnd,
            callback_msg,
            hicon,
            last_accent: initial_accent.to_string(),
            last_tooltip: initial_tip.to_string(),
            added: false,
        };
        this.add_to_shell();
        this
    }

    fn base_nid(&self) -> NotifyIconDataW {
        let mut nid: NotifyIconDataW = unsafe { zeroed() };
        nid.cb_size = size_of::<NotifyIconDataW>() as u32;
        nid.hwnd = self.hwnd;
        nid.u_id = TRAY_UID;
        nid
    }

    fn add_to_shell(&mut self) {
        let mut nid = self.base_nid();
        nid.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.u_callback_message = self.callback_msg;
        nid.h_icon = self.hicon;
        copy_utf16_fixed(&mut nid.sz_tip, &self.last_tooltip);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
        self.added = ok != 0;
    }

    /// Re-adds the tray icon (e.g., after Explorer restarts and broadcasts `TaskbarCreated`).
    pub fn recreate(&mut self) {
        self.add_to_shell();
    }

    pub fn update(&mut self, accent_hex: &str, tooltip: &str) {
        let accent_changed = !self.last_accent.eq_ignore_ascii_case(accent_hex);
        let tip_changed = self.last_tooltip != tooltip;

        let mut old_hicon: isize = 0;
        let mut flags: u32 = 0;

        if accent_changed {
            let icon_size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
            let new_hicon = create_tray_hicon(accent_hex, icon_size);
            if new_hicon != 0 {
                old_hicon = self.hicon;
                self.hicon = new_hicon;
                self.last_accent = accent_hex.to_string();
                flags |= NIF_ICON;
            }
        }

        if tip_changed {
            self.last_tooltip = tooltip.to_string();
            flags |= NIF_TIP;
        }

        if flags == 0 && self.added {
            return;
        }

        let mut nid = self.base_nid();
        if !self.added {
            nid.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.u_callback_message = self.callback_msg;
            nid.h_icon = self.hicon;
            copy_utf16_fixed(&mut nid.sz_tip, &self.last_tooltip);
            self.added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) } != 0;
        } else {
            nid.u_flags = flags;
            nid.h_icon = self.hicon;
            if (flags & NIF_TIP) != 0 {
                copy_utf16_fixed(&mut nid.sz_tip, &self.last_tooltip);
            }
            unsafe {
                Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }

        if old_hicon != 0 {
            unsafe {
                DestroyIcon(old_hicon);
            }
        }
    }

    pub fn show_balloon(&self, title: &str, content: &str) {
        if !self.added {
            return;
        }
        let mut nid = self.base_nid();
        nid.u_flags = NIF_INFO;
        nid.dw_info_flags = NIIF_NOSOUND;
        copy_utf16_fixed(&mut nid.sz_info_title, title);
        copy_utf16_fixed(&mut nid.sz_info, content);
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_context_menu(&self, hwnd: isize, state: &TrayMenuState) -> Option<TrayCommand> {
        show_tray_context_menu(hwnd, state)
    }
}

pub fn show_tray_context_menu(hwnd: isize, state: &TrayMenuState) -> Option<TrayCommand> {
    unsafe {
            let hmenu = CreatePopupMenu();
            if hmenu == 0 {
                return None;
            }

            // 1. Hide Window / Show Window
            let toggle_label = to_wide(if state.window_visible {
                "Hide Window"
            } else {
                "Show Window"
            });
            AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_WINDOW as usize, toggle_label.as_ptr());

            // 2. Pin on Top (checkbox)
            let pin_label = to_wide("Pin on Top");
            let pin_flags = MF_STRING | if state.pinned { MF_CHECKED } else { MF_UNCHECKED };
            AppendMenuW(hmenu, pin_flags, CMD_TOGGLE_PIN as usize, pin_label.as_ptr());

            // 3. Snap to Corner submenu
            let snap_sub = CreatePopupMenu();
            if snap_sub != 0 {
                let tr = to_wide("Top Right");
                let br = to_wide("Bottom Right");
                let tl = to_wide("Top Left");
                let bl = to_wide("Bottom Left");
                AppendMenuW(snap_sub, MF_STRING, CMD_SNAP_TOP_RIGHT as usize, tr.as_ptr());
                AppendMenuW(snap_sub, MF_STRING, CMD_SNAP_BOTTOM_RIGHT as usize, br.as_ptr());
                AppendMenuW(snap_sub, MF_STRING, CMD_SNAP_TOP_LEFT as usize, tl.as_ptr());
                AppendMenuW(snap_sub, MF_STRING, CMD_SNAP_BOTTOM_LEFT as usize, bl.as_ptr());

                let snap_label = to_wide("Snap to Corner");
                AppendMenuW(hmenu, MF_POPUP, snap_sub as usize, snap_label.as_ptr());
            }

            // 4. Separator
            AppendMenuW(hmenu, MF_SEPARATOR, 0, null());

            // 5. Refresh Now
            let refresh_label = to_wide("Refresh Now");
            AppendMenuW(hmenu, MF_STRING, CMD_REFRESH_NOW as usize, refresh_label.as_ptr());

            // 6. Discover Agents (ACP)
            let acp_label = to_wide("Discover Agents (ACP)");
            AppendMenuW(hmenu, MF_STRING, CMD_DISCOVER_ACP as usize, acp_label.as_ptr());

            // 7. Update item (matches src/main/index.js:222-245)
            let available_version = if state.updater_status == "available" {
                state
                    .latest_version
                    .as_deref()
                    .filter(|v| !v.is_empty())
            } else {
                None
            };
            if let Some(ver) = available_version {
                let label = to_wide(&format!("Update to v{}\u{2026}", ver));
                AppendMenuW(hmenu, MF_STRING, CMD_UPDATE_ACTION as usize, label.as_ptr());
            } else {
                let label_text = if state.updater_status == "checking" {
                    "Checking for Updates\u{2026}"
                } else {
                    "Check for Updates"
                };
                let enabled = state.updater_status != "checking"
                    && state.updater_status != "downloading"
                    && state.updater_status != "applying";
                let flags = if enabled {
                    MF_STRING
                } else {
                    MF_STRING | MF_GRAYED | MF_DISABLED
                };
                let label = to_wide(label_text);
                AppendMenuW(hmenu, flags, CMD_CHECK_UPDATES as usize, label.as_ptr());
            }

            // 8. Separator
            AppendMenuW(hmenu, MF_SEPARATOR, 0, null());

            // 9. Quit Usage Watch
            let quit_label = to_wide("Quit Usage Watch");
            AppendMenuW(hmenu, MF_STRING, CMD_QUIT as usize, quit_label.as_ptr());

            // Required Win32 sequence so clicking outside dismisses the tray menu cleanly.
            SetForegroundWindow(hwnd);
            let mut pt = Point { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            let cmd = TrackPopupMenuEx(
                hmenu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                hwnd,
                null_mut(),
            ) as u32;
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(hmenu);

            match cmd {
                CMD_TOGGLE_WINDOW => Some(TrayCommand::ToggleWindow),
                CMD_TOGGLE_PIN => Some(TrayCommand::TogglePin),
                CMD_SNAP_TOP_RIGHT => Some(TrayCommand::SnapCorner("top-right")),
                CMD_SNAP_BOTTOM_RIGHT => Some(TrayCommand::SnapCorner("bottom-right")),
                CMD_SNAP_TOP_LEFT => Some(TrayCommand::SnapCorner("top-left")),
                CMD_SNAP_BOTTOM_LEFT => Some(TrayCommand::SnapCorner("bottom-left")),
                CMD_REFRESH_NOW => Some(TrayCommand::RefreshNow),
                CMD_DISCOVER_ACP => Some(TrayCommand::DiscoverAcp),
                CMD_UPDATE_ACTION => Some(TrayCommand::UpdateAction),
                CMD_CHECK_UPDATES => Some(TrayCommand::CheckUpdates),
                CMD_QUIT => Some(TrayCommand::Quit),
                _ => None,
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = self.base_nid();
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
        if self.hicon != 0 {
            unsafe {
                DestroyIcon(self.hicon);
            }
            self.hicon = 0;
        }
    }
}
