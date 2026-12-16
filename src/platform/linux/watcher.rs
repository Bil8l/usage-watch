//! Native Linux `inotify` multiplexed recursive directory watcher (zero crate dependencies).
//! All directory watches share a single `inotify` fd and a single background poll thread.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_short, c_void, CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, ThreadId};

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
    fn inotify_rm_watch(fd: c_int, wd: c_int) -> c_int;
    fn pipe(fds: *mut c_int) -> c_int;
    fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
}

struct SubEntry {
    id: u64,
    base_dir: PathBuf,
    recursive: bool,
    wds: HashMap<c_int, PathBuf>,
    on_event: Box<dyn Fn(&str) + Send + 'static>,
}

enum MuxCmd {
    Add {
        id: u64,
        dir: PathBuf,
        recursive: bool,
        on_event: Box<dyn Fn(&str) + Send + 'static>,
        ack: Arc<(Mutex<Option<bool>>, Condvar)>,
    },
    Remove {
        id: u64,
        done: Arc<(Mutex<bool>, Condvar)>,
    },
}

struct InotifyMux {
    wake_write_fd: c_int,
    cmds: Arc<Mutex<Vec<MuxCmd>>>,
    thread_id: ThreadId,
}

static NEXT_WATCH_ID: AtomicU64 = AtomicU64::new(1);
static INOTIFY_MUX: OnceLock<Option<InotifyMux>> = OnceLock::new();

fn wake_mux(fd: c_int) {
    let byte: u8 = 1;
    unsafe {
        let _ = write(fd, &byte as *const u8 as *const c_void, 1);
    }
}

fn add_watch_recursive(
    ifd: c_int,
    base: &Path,
    dir: &Path,
    recursive: bool,
    sub_wds: &mut HashMap<c_int, PathBuf>,
    wd_refs: &mut HashMap<c_int, usize>,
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
    if sub_wds.insert(wd, rel).is_none() {
        *wd_refs.entry(wd).or_insert(0) += 1;
    }

    if recursive {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if let Ok(ft) = entry.file_type() {
                    if ft.is_dir() {
                        add_watch_recursive(
                            ifd,
                            base,
                            &entry.path(),
                            true,
                            sub_wds,
                            wd_refs,
                            depth + 1,
                        );
                    }
                }
            }
        }
    }
}

fn global_mux() -> Option<&'static InotifyMux> {
    INOTIFY_MUX
        .get_or_init(|| {
            let ifd = unsafe { inotify_init1(IN_NONBLOCK | IN_CLOEXEC) };
            if ifd < 0 {
                return None;
            }
            let mut fds = [-1 as c_int; 2];
            if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
                unsafe { close(ifd) };
                return None;
            }
            let wake_read_fd = fds[0];
            let wake_write_fd = fds[1];

            let cmds: Arc<Mutex<Vec<MuxCmd>>> = Arc::new(Mutex::new(Vec::new()));
            let cmds_bg = Arc::clone(&cmds);

            let jh = thread::Builder::new()
                .name("uw-inotify-mux".to_string())
                .spawn(move || mux_loop(ifd, wake_read_fd, cmds_bg))
                .ok();
            let Some(handle) = jh else {
                unsafe {
                    close(ifd);
                    close(wake_read_fd);
                    close(wake_write_fd);
                }
                return None;
            };
            let thread_id = handle.thread().id();
            Some(InotifyMux {
                wake_write_fd,
                cmds,
                thread_id,
            })
        })
        .as_ref()
}

fn mux_loop(ifd: c_int, wake_read_fd: c_int, cmds: Arc<Mutex<Vec<MuxCmd>>>) {
    let mut subs: Vec<SubEntry> = Vec::new();
    let mut wd_refs: HashMap<c_int, usize> = HashMap::new();
    let mut buf = vec![0u8; 16 * 1024];
    let mut wake_drain = [0u8; 64];
    let mut pfds = [
        PollFd {
            fd: wake_read_fd,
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
        let pending = {
            let mut g = cmds.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *g)
        };
        for cmd in pending {
            match cmd {
                MuxCmd::Add {
                    id,
                    dir,
                    recursive,
                    on_event,
                    ack,
                } => {
                    let mut sub_wds: HashMap<c_int, PathBuf> = HashMap::new();
                    add_watch_recursive(ifd, &dir, &dir, recursive, &mut sub_wds, &mut wd_refs, 0);
                    let ok = !sub_wds.is_empty();
                    if ok {
                        subs.push(SubEntry {
                            id,
                            base_dir: dir,
                            recursive,
                            wds: sub_wds,
                            on_event,
                        });
                    }
                    let mut g = ack.0.lock().unwrap_or_else(|e| e.into_inner());
                    *g = Some(ok);
                    ack.1.notify_one();
                }
                MuxCmd::Remove { id, done } => {
                    if let Some(pos) = subs.iter().position(|s| s.id == id) {
                        let sub = subs.swap_remove(pos);
                        for wd in sub.wds.keys() {
                            if let Some(cnt) = wd_refs.get_mut(wd) {
                                *cnt = cnt.saturating_sub(1);
                                if *cnt == 0 {
                                    wd_refs.remove(wd);
                                    unsafe {
                                        let _ = inotify_rm_watch(ifd, *wd);
                                    }
                                }
                            }
                        }
                    }
                    let mut g = done.0.lock().unwrap_or_else(|e| e.into_inner());
                    *g = true;
                    done.1.notify_one();
                }
            }
        }

        pfds[0].revents = 0;
        pfds[1].revents = 0;
        let prc = unsafe { poll(pfds.as_mut_ptr(), 2, -1) };
        if prc < 0 {
            continue;
        }
        if (pfds[0].revents & POLLIN) != 0 {
            unsafe {
                let _ = read(
                    wake_read_fd,
                    wake_drain.as_mut_ptr() as *mut c_void,
                    wake_drain.len(),
                );
            }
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
                    let name_ptr =
                        unsafe { buf.as_ptr().add(offset + hdr_size) as *const c_char };
                    let name = unsafe { CStr::from_ptr(name_ptr).to_string_lossy() };
                    if !name.is_empty() {
                        for sub in &mut subs {
                            if let Some(rel_dir) = sub.wds.get(&ev.wd).cloned() {
                                let rel_path = if rel_dir.as_os_str().is_empty() {
                                    PathBuf::from(name.as_ref())
                                } else {
                                    rel_dir.join(name.as_ref())
                                };
                                if sub.recursive
                                    && (ev.mask & IN_ISDIR) != 0
                                    && (ev.mask & (IN_CREATE | IN_MOVED_TO)) != 0
                                {
                                    let full_sub = sub.base_dir.join(&rel_path);
                                    if full_sub.is_dir() {
                                        add_watch_recursive(
                                            ifd,
                                            &sub.base_dir,
                                            &full_sub,
                                            true,
                                            &mut sub.wds,
                                            &mut wd_refs,
                                            1,
                                        );
                                    }
                                }
                                let rel_str = rel_path.to_string_lossy();
                                (sub.on_event)(&rel_str);
                            }
                        }
                    }
                }
                offset = next_offset;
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
        wake_mux(mux.wake_write_fd);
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
    if !dir.is_dir() {
        return None;
    }
    let mux = global_mux()?;
    let id = NEXT_WATCH_ID.fetch_add(1, Ordering::Relaxed);
    let ack = Arc::new((Mutex::new(None), Condvar::new()));
    {
        let mut g = mux.cmds.lock().unwrap_or_else(|e| e.into_inner());
        g.push(MuxCmd::Add {
            id,
            dir,
            recursive,
            on_event: Box::new(on_event),
            ack: Arc::clone(&ack),
        });
    }
    wake_mux(mux.wake_write_fd);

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
