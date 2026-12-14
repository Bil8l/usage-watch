//! Native Linux `inotify` recursive directory watcher (zero crate dependencies).

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_short, c_void, CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

const IN_NONBLOCK: c_int = 0x0000_0800;
const IN_CLOEXEC: c_int = 0x0008_0000;

const IN_MODIFY: u32 = 0x0000_0002;
const IN_CLOSE_WRITE: u32 = 0x0000_0008;
const IN_MOVED_FROM: u32 = 0x0000_0040;
const IN_MOVED_TO: u32 = 0x0000_0080;
const IN_CREATE: u32 = 0x0000_0100;
const IN_DELETE: u32 = 0x0000_0200;
const IN_ISDIR: u32 = 0x4000_0000;

const WATCH_MASK: u32 =
    IN_MODIFY | IN_CLOSE_WRITE | IN_MOVED_FROM | IN_MOVED_TO | IN_CREATE | IN_DELETE;

const POLLIN: c_short = 0x0001;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

#[repr(C)]
struct InotifyEvent {
    wd: c_int,
    mask: u32,
    cookie: u32,
    len: u32,
}

extern "C" {
    fn inotify_init1(flags: c_int) -> c_int;
    fn inotify_add_watch(fd: c_int, pathname: *const c_char, mask: u32) -> c_int;
    fn pipe(fds: *mut c_int) -> c_int;
    fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
}

pub struct DirWatcher {
    stop_write_fd: c_int,
    thread: Option<JoinHandle<()>>,
}

unsafe impl Send for DirWatcher {}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        if self.stop_write_fd >= 0 {
            let byte: u8 = 1;
            unsafe {
                let _ = write(self.stop_write_fd, &byte as *const u8 as *const c_void, 1);
                close(self.stop_write_fd);
            }
            self.stop_write_fd = -1;
        }
        if let Some(jh) = self.thread.take() {
            let _ = jh.join();
        }
    }
}

fn add_watch_recursive(
    ifd: c_int,
    base: &Path,
    dir: &Path,
    recursive: bool,
    wd_map: &mut HashMap<c_int, PathBuf>,
    depth: usize,
) {
    if depth > 6 {
        return;
    }
    let Ok(c_path) = CString::new(dir.to_string_lossy().as_bytes()) else {
        return;
    };
    let wd = unsafe { inotify_add_watch(ifd, c_path.as_ptr(), WATCH_MASK) };
    if wd < 0 {
        return;
    }
    let rel = dir
        .strip_prefix(base)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    wd_map.insert(wd, rel);

    if recursive {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if let Ok(ft) = entry.file_type() {
                    if ft.is_dir() {
                        add_watch_recursive(ifd, base, &entry.path(), true, wd_map, depth + 1);
                    }
                }
            }
        }
    }
}

pub fn watch_dir<F>(dir: PathBuf, recursive: bool, on_event: F) -> Option<DirWatcher>
where
    F: Fn(&str) + Send + 'static,
{
    if !dir.is_dir() {
        return None;
    }
    let ifd = unsafe { inotify_init1(IN_NONBLOCK | IN_CLOEXEC) };
    if ifd < 0 {
        return None;
    }
    let mut fds = [-1 as c_int; 2];
    if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
        unsafe { close(ifd) };
        return None;
    }
    let stop_read_fd = fds[0];
    let stop_write_fd = fds[1];

    let mut wd_map: HashMap<c_int, PathBuf> = HashMap::new();
    add_watch_recursive(ifd, &dir, &dir, recursive, &mut wd_map, 0);
    if wd_map.is_empty() {
        unsafe {
            close(ifd);
            close(stop_read_fd);
            close(stop_write_fd);
        }
        return None;
    }

    let jh = thread::Builder::new()
        .name("uw-inotify".to_string())
        .spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            let mut pfds = [
                PollFd {
                    fd: stop_read_fd,
                    events: POLLIN,
                    revents: 0,
                },
                PollFd {
                    fd: ifd,
                    events: POLLIN,
                    revents: 0,
                },
            ];
            let hdr_size = std::mem::size_of::<InotifyEvent>();

            loop {
                pfds[0].revents = 0;
                pfds[1].revents = 0;
                let prc = unsafe { poll(pfds.as_mut_ptr(), 2, -1) };
                if prc < 0 {
                    continue;
                }
                if (pfds[0].revents & POLLIN) != 0 {
                    break;
                }
                if (pfds[1].revents & POLLIN) == 0 {
                    continue;
                }

                loop {
                    let n = unsafe { read(ifd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
                    if n <= 0 {
                        break;
                    }
                    let total = n as usize;
                    let mut offset = 0usize;
                    while offset + hdr_size <= total {
                        let ev = unsafe { &*(buf.as_ptr().add(offset) as *const InotifyEvent) };
                        let name_len = ev.len as usize;
                        let next_offset = offset + hdr_size + name_len;
                        if next_offset > total {
                            break;
                        }
                        if name_len > 0 {
                            let name_ptr = unsafe { buf.as_ptr().add(offset + hdr_size) as *const c_char };
                            let name = unsafe { CStr::from_ptr(name_ptr).to_string_lossy() };
                            if !name.is_empty() {
                                if let Some(rel_dir) = wd_map.get(&ev.wd).cloned() {
                                    let rel_path = if rel_dir.as_os_str().is_empty() {
                                        PathBuf::from(name.as_ref())
                                    } else {
                                        rel_dir.join(name.as_ref())
                                    };
                                    if recursive && (ev.mask & IN_ISDIR) != 0 && (ev.mask & (IN_CREATE | IN_MOVED_TO)) != 0 {
                                        let full_sub = dir.join(&rel_path);
                                        if full_sub.is_dir() {
                                            add_watch_recursive(ifd, &dir, &full_sub, true, &mut wd_map, 1);
                                        }
                                    }
                                    let rel_str = rel_path.to_string_lossy();
                                    on_event(&rel_str);
                                }
                            }
                        }
                        offset = next_offset;
                    }
                }
            }

            unsafe {
                close(ifd);
                close(stop_read_fd);
            }
        })
        .ok()?;

    Some(DirWatcher {
        stop_write_fd,
        thread: Some(jh),
    })
}
