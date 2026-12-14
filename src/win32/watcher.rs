use std::ffi::c_void;
use std::path::PathBuf;
use std::thread::{self, JoinHandle};

use crate::win32::process::to_wide;

const FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const FILE_SHARE_DELETE: u32 = 0x0000_0004;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

const FILE_NOTIFY_CHANGE_FILE_NAME: u32 = 0x0000_0001;
const FILE_NOTIFY_CHANGE_DIR_NAME: u32 = 0x0000_0002;
const FILE_NOTIFY_CHANGE_SIZE: u32 = 0x0000_0008;
const FILE_NOTIFY_CHANGE_LAST_WRITE: u32 = 0x0000_0010;
const FILE_NOTIFY_CHANGE_CREATION: u32 = 0x0000_0040;

const ERROR_IO_PENDING: u32 = 997;
const WAIT_OBJECT_0: u32 = 0x0000_0000;
const INFINITE: u32 = 0xFFFF_FFFF;
const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: *mut c_void,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *const c_void,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: *mut c_void,
    ) -> *mut c_void;
    fn CreateEventW(
        lp_event_attributes: *const c_void,
        b_manual_reset: i32,
        b_initial_state: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn SetEvent(h_event: *mut c_void) -> i32;
    fn ResetEvent(h_event: *mut c_void) -> i32;
    fn ReadDirectoryChangesW(
        h_directory: *mut c_void,
        lp_buffer: *mut c_void,
        n_buffer_length: u32,
        b_watch_subtree: i32,
        dw_notify_filter: u32,
        lp_bytes_returned: *mut u32,
        lp_overlapped: *mut Overlapped,
        lp_completion_routine: *const c_void,
    ) -> i32;
    fn WaitForMultipleObjects(
        n_count: u32,
        lp_handles: *const *mut c_void,
        b_wait_all: i32,
        dw_milliseconds: u32,
    ) -> u32;
    fn GetOverlappedResult(
        h_file: *mut c_void,
        lp_overlapped: *mut Overlapped,
        lp_number_of_bytes_transferred: *mut u32,
        b_wait: i32,
    ) -> i32;
    fn CancelIoEx(h_file: *mut c_void, lp_overlapped: *mut Overlapped) -> i32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

#[derive(Copy, Clone)]
struct SendHandle(*mut c_void);

unsafe impl Send for SendHandle {}

impl SendHandle {
    #[inline]
    fn raw(self) -> *mut c_void {
        self.0
    }
}

pub struct DirWatcher {
    stop_event: *mut c_void,
    thread: Option<JoinHandle<()>>,
}

unsafe impl Send for DirWatcher {}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        if !self.stop_event.is_null() {
            unsafe {
                SetEvent(self.stop_event);
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if !self.stop_event.is_null() {
            unsafe {
                CloseHandle(self.stop_event);
            }
            self.stop_event = std::ptr::null_mut();
        }
    }
}

pub fn watch_dir<F>(dir: PathBuf, recursive: bool, on_event: F) -> Option<DirWatcher>
where
    F: Fn(&str) + Send + 'static,
{
    let dir_str = dir.to_string_lossy();
    let wide_dir = to_wide(&dir_str);

    let dir_handle = unsafe {
        CreateFileW(
            wide_dir.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        )
    };
    if dir_handle.is_null() || dir_handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let stop_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if stop_event.is_null() {
        unsafe {
            CloseHandle(dir_handle);
        }
        return None;
    }

    let io_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if io_event.is_null() {
        unsafe {
            CloseHandle(stop_event);
            CloseHandle(dir_handle);
        }
        return None;
    }

    let h_dir_send = SendHandle(dir_handle);
    let h_stop_send = SendHandle(stop_event);
    let h_io_send = SendHandle(io_event);

    let thread = thread::Builder::new()
        .name("uw-dir-watcher".to_string())
        .spawn(move || {
            let h_dir = h_dir_send.raw();
            let h_stop = h_stop_send.raw();
            let h_io = h_io_send.raw();

            let filter = FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_DIR_NAME
                | FILE_NOTIFY_CHANGE_SIZE
                | FILE_NOTIFY_CHANGE_LAST_WRITE
                | FILE_NOTIFY_CHANGE_CREATION;

            // 32 KiB 4-byte-aligned buffer for FILE_NOTIFY_INFORMATION entries
            let mut buf = vec![0u32; 8192];
            let buf_bytes = (buf.len() * std::mem::size_of::<u32>()) as u32;
            let watch_sub = if recursive { 1 } else { 0 };
            let wait_handles = [h_stop, h_io];

            loop {
                unsafe {
                    ResetEvent(h_io);
                }
                let mut overlapped = Overlapped {
                    internal: 0,
                    internal_high: 0,
                    offset: 0,
                    offset_high: 0,
                    h_event: h_io,
                };

                let issued = unsafe {
                    ReadDirectoryChangesW(
                        h_dir,
                        buf.as_mut_ptr() as *mut c_void,
                        buf_bytes,
                        watch_sub,
                        filter,
                        std::ptr::null_mut(),
                        &mut overlapped,
                        std::ptr::null(),
                    )
                };
                if issued == 0 {
                    let err = unsafe { GetLastError() };
                    if err != ERROR_IO_PENDING {
                        break;
                    }
                }

                let wait_res = unsafe {
                    WaitForMultipleObjects(2, wait_handles.as_ptr(), 0, INFINITE)
                };

                if wait_res == WAIT_OBJECT_0 {
                    // Stop signaled: cancel pending overlapped I/O and wait until kernel releases buffers.
                    unsafe {
                        CancelIoEx(h_dir, &mut overlapped);
                        let mut dummy: u32 = 0;
                        GetOverlappedResult(h_dir, &mut overlapped, &mut dummy, 1);
                    }
                    break;
                } else if wait_res == WAIT_OBJECT_0 + 1 {
                    let mut transferred: u32 = 0;
                    let ok = unsafe {
                        GetOverlappedResult(h_dir, &mut overlapped, &mut transferred, 0)
                    };
                    if ok == 0 {
                        break;
                    }
                    if transferred == 0 {
                        // Overflow / coalesced notification
                        on_event("");
                        continue;
                    }
                    let raw = unsafe {
                        std::slice::from_raw_parts(
                            buf.as_ptr() as *const u8,
                            (transferred as usize).min(buf_bytes as usize),
                        )
                    };
                    parse_notify_buffer(raw, &on_event);
                } else {
                    unsafe {
                        CancelIoEx(h_dir, &mut overlapped);
                        let mut dummy: u32 = 0;
                        GetOverlappedResult(h_dir, &mut overlapped, &mut dummy, 1);
                    }
                    break;
                }
            }

            unsafe {
                CloseHandle(h_io);
                CloseHandle(h_dir);
            }
        });

    match thread {
        Ok(handle) => Some(DirWatcher {
            stop_event,
            thread: Some(handle),
        }),
        Err(_) => {
            unsafe {
                CloseHandle(io_event);
                CloseHandle(stop_event);
                CloseHandle(dir_handle);
            }
            None
        }
    }
}

fn parse_notify_buffer<F: Fn(&str)>(raw: &[u8], on_event: &F) {
    let mut offset: usize = 0;
    while offset + 12 <= raw.len() {
        let next_offset =
            u32::from_le_bytes([raw[offset], raw[offset + 1], raw[offset + 2], raw[offset + 3]])
                as usize;
        let name_byte_len = u32::from_le_bytes([
            raw[offset + 8],
            raw[offset + 9],
            raw[offset + 10],
            raw[offset + 11],
        ]) as usize;

        let name_start = offset + 12;
        let name_end = name_start.saturating_add(name_byte_len).min(raw.len());
        if name_end > name_start {
            let u16_count = (name_end - name_start) / 2;
            let mut u16s = Vec::with_capacity(u16_count);
            for i in 0..u16_count {
                let idx = name_start + i * 2;
                u16s.push(u16::from_le_bytes([raw[idx], raw[idx + 1]]));
            }
            let name = String::from_utf16_lossy(&u16s);
            on_event(&name);
        }

        if next_offset == 0 {
            break;
        }
        let next = offset.saturating_add(next_offset);
        if next <= offset || next >= raw.len() {
            break;
        }
        offset = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn watch_dir_detects_write_and_drops_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "uw_watch_test_{}",
            crate::win32::crypto::random_uuid_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let events_clone = Arc::clone(&events);

        let watcher = watch_dir(dir.clone(), false, move |name| {
            if let Ok(mut g) = events_clone.lock() {
                g.push(name.to_string());
            }
        })
        .expect("watch_dir should succeed");

        // Give watcher thread a brief moment to arm ReadDirectoryChangesW
        thread::sleep(Duration::from_millis(50));
        let test_file = dir.join("hello.txt");
        std::fs::write(&test_file, b"hello watcher").unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_file = false;
        while Instant::now() < deadline {
            if let Ok(g) = events.lock() {
                if g.iter().any(|s| s.eq_ignore_ascii_case("hello.txt")) {
                    saw_file = true;
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }

        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(saw_file, "expected watcher to report hello.txt");
    }
}
