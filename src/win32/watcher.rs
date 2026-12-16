use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, ThreadId};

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
const MAX_MUX_WATCHES: usize = 63; // MAXIMUM_WAIT_OBJECTS (64) - 1 wake event

const WATCH_FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
    | FILE_NOTIFY_CHANGE_DIR_NAME
    | FILE_NOTIFY_CHANGE_SIZE
    | FILE_NOTIFY_CHANGE_LAST_WRITE
    | FILE_NOTIFY_CHANGE_CREATION;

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
unsafe impl Sync for SendHandle {}

impl SendHandle {
    #[inline]
    fn raw(self) -> *mut c_void {
        self.0
    }
}

struct WatchSlot {
    id: u64,
    h_dir: *mut c_void,
    h_io: *mut c_void,
    recursive: bool,
    // Heap-allocated so kernel pointers remain stable even when Vec<WatchSlot> reallocates.
    overlapped: Box<Overlapped>,
    buf: Box<[u32]>,
    on_event: Box<dyn Fn(&str) + Send + 'static>,
}

impl WatchSlot {
    fn arm(&mut self) -> bool {
        unsafe {
            ResetEvent(self.h_io);
        }
        *self.overlapped = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: self.h_io,
        };
        let buf_bytes = (self.buf.len() * std::mem::size_of::<u32>()) as u32;
        let issued = unsafe {
            ReadDirectoryChangesW(
                self.h_dir,
                self.buf.as_mut_ptr() as *mut c_void,
                buf_bytes,
                if self.recursive { 1 } else { 0 },
                WATCH_FILTER,
                std::ptr::null_mut(),
                &mut *self.overlapped as *mut Overlapped,
                std::ptr::null(),
            )
        };
        if issued == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return false;
            }
        }
        true
    }

    fn cancel_and_close(mut self) {
        unsafe {
            CancelIoEx(self.h_dir, &mut *self.overlapped as *mut Overlapped);
            let mut dummy: u32 = 0;
            GetOverlappedResult(
                self.h_dir,
                &mut *self.overlapped as *mut Overlapped,
                &mut dummy,
                1,
            );
            CloseHandle(self.h_io);
            CloseHandle(self.h_dir);
        }
    }
}

enum MuxCmd {
    Add {
        id: u64,
        h_dir: SendHandle,
        h_io: SendHandle,
        recursive: bool,
        on_event: Box<dyn Fn(&str) + Send + 'static>,
        ack: Arc<(Mutex<Option<bool>>, Condvar)>,
    },
    Remove {
        id: u64,
        done: Arc<(Mutex<bool>, Condvar)>,
    },
}

struct WatcherMux {
    wake_event: SendHandle,
    cmds: Arc<Mutex<Vec<MuxCmd>>>,
    thread_id: ThreadId,
}

static NEXT_WATCH_ID: AtomicU64 = AtomicU64::new(1);
static WATCHER_MUX: OnceLock<Option<WatcherMux>> = OnceLock::new();

fn global_mux() -> Option<&'static WatcherMux> {
    WATCHER_MUX
        .get_or_init(|| {
            let wake_raw = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if wake_raw.is_null() {
                return None;
            }
            let wake_event = SendHandle(wake_raw);
            let cmds: Arc<Mutex<Vec<MuxCmd>>> = Arc::new(Mutex::new(Vec::new()));
            let cmds_bg = Arc::clone(&cmds);
            let wake_bg = wake_event;

            let jh = thread::Builder::new()
                .name("uw-dir-watcher-mux".to_string())
                .spawn(move || mux_loop(wake_bg, cmds_bg))
                .ok();
            let Some(handle) = jh else {
                unsafe {
                    CloseHandle(wake_raw);
                }
                return None;
            };
            let thread_id = handle.thread().id();
            Some(WatcherMux {
                wake_event,
                cmds,
                thread_id,
            })
        })
        .as_ref()
}

fn mux_loop(wake_event: SendHandle, cmds: Arc<Mutex<Vec<MuxCmd>>>) {
    let h_wake = wake_event.raw();
    let mut slots: Vec<WatchSlot> = Vec::new();
    let mut wait_handles: Vec<*mut c_void> = Vec::with_capacity(64);

    loop {
        // Reset wake event BEFORE locking/draining commands so concurrent producers cannot lose a wakeup.
        unsafe {
            ResetEvent(h_wake);
        }
        let pending = {
            let mut g = cmds.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *g)
        };

        for cmd in pending {
            match cmd {
                MuxCmd::Add {
                    id,
                    h_dir,
                    h_io,
                    recursive,
                    on_event,
                    ack,
                } => {
                    let ok = if slots.len() >= MAX_MUX_WATCHES {
                        unsafe {
                            CloseHandle(h_io.raw());
                            CloseHandle(h_dir.raw());
                        }
                        false
                    } else {
                        // 16 KiB for recursive trees, 4 KiB for flat auth/config dirs
                        let words = if recursive { 4096 } else { 1024 };
                        let mut slot = WatchSlot {
                            id,
                            h_dir: h_dir.raw(),
                            h_io: h_io.raw(),
                            recursive,
                            overlapped: Box::new(Overlapped {
                                internal: 0,
                                internal_high: 0,
                                offset: 0,
                                offset_high: 0,
                                h_event: h_io.raw(),
                            }),
                            buf: vec![0u32; words].into_boxed_slice(),
                            on_event,
                        };
                        if slot.arm() {
                            slots.push(slot);
                            true
                        } else {
                            unsafe {
                                CloseHandle(slot.h_io);
                                CloseHandle(slot.h_dir);
                            }
                            false
                        }
                    };
                    let mut g = ack.0.lock().unwrap_or_else(|e| e.into_inner());
                    *g = Some(ok);
                    ack.1.notify_one();
                }
                MuxCmd::Remove { id, done } => {
                    if let Some(pos) = slots.iter().position(|s| s.id == id) {
                        let slot = slots.swap_remove(pos);
                        slot.cancel_and_close();
                    }
                    let mut g = done.0.lock().unwrap_or_else(|e| e.into_inner());
                    *g = true;
                    done.1.notify_one();
                }
            }
        }

        wait_handles.clear();
        wait_handles.push(h_wake);
        for slot in &slots {
            wait_handles.push(slot.h_io);
        }

        let wait_res = unsafe {
            WaitForMultipleObjects(
                wait_handles.len() as u32,
                wait_handles.as_ptr(),
                0,
                INFINITE,
            )
        };

        if wait_res == WAIT_OBJECT_0 {
            continue;
        }
        let max_valid = WAIT_OBJECT_0 + (wait_handles.len() as u32);
        if wait_res > WAIT_OBJECT_0 && wait_res < max_valid {
            let idx = (wait_res - WAIT_OBJECT_0 - 1) as usize;
            if idx < slots.len() {
                let mut transferred: u32 = 0;
                let ok = unsafe {
                    GetOverlappedResult(
                        slots[idx].h_dir,
                        &mut *slots[idx].overlapped as *mut Overlapped,
                        &mut transferred,
                        0,
                    )
                };
                if ok == 0 {
                    let broken = slots.swap_remove(idx);
                    unsafe {
                        CloseHandle(broken.h_io);
                        CloseHandle(broken.h_dir);
                    }
                    continue;
                }

                if transferred == 0 {
                    (slots[idx].on_event)("");
                } else {
                    let buf_bytes = slots[idx].buf.len() * std::mem::size_of::<u32>();
                    let raw = unsafe {
                        std::slice::from_raw_parts(
                            slots[idx].buf.as_ptr() as *const u8,
                            (transferred as usize).min(buf_bytes),
                        )
                    };
                    parse_notify_buffer(raw, &|name| (slots[idx].on_event)(name));
                }

                if !slots[idx].arm() {
                    let broken = slots.swap_remove(idx);
                    unsafe {
                        CloseHandle(broken.h_io);
                        CloseHandle(broken.h_dir);
                    }
                }
            }
        }
    }
}

pub struct DirWatcher {
    id: u64,
}

unsafe impl Send for DirWatcher {}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        if self.id == 0 {
            return;
        }
        let id = self.id;
        self.id = 0;
        let Some(mux) = global_mux() else {
            return;
        };
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        {
            let mut g = mux.cmds.lock().unwrap_or_else(|e| e.into_inner());
            g.push(MuxCmd::Remove {
                id,
                done: Arc::clone(&done),
            });
        }
        unsafe {
            SetEvent(mux.wake_event.raw());
        }
        if thread::current().id() != mux.thread_id {
            let mut g = done.0.lock().unwrap_or_else(|e| e.into_inner());
            while !*g {
                g = done.1.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

pub fn watch_dir<F>(dir: PathBuf, recursive: bool, on_event: F) -> Option<DirWatcher>
where
    F: Fn(&str) + Send + 'static,
{
    let mux = global_mux()?;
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

    let io_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if io_event.is_null() {
        unsafe {
            CloseHandle(dir_handle);
        }
        return None;
    }

    let id = NEXT_WATCH_ID.fetch_add(1, Ordering::Relaxed);
    let ack = Arc::new((Mutex::new(None), Condvar::new()));
    {
        let mut g = mux.cmds.lock().unwrap_or_else(|e| e.into_inner());
        g.push(MuxCmd::Add {
            id,
            h_dir: SendHandle(dir_handle),
            h_io: SendHandle(io_event),
            recursive,
            on_event: Box::new(on_event),
            ack: Arc::clone(&ack),
        });
    }
    unsafe {
        SetEvent(mux.wake_event.raw());
    }

    if thread::current().id() != mux.thread_id {
        let mut g = ack.0.lock().unwrap_or_else(|e| e.into_inner());
        while g.is_none() {
            g = ack.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        if *g != Some(true) {
            return None;
        }
    }

    Some(DirWatcher { id })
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
