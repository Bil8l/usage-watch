//! Native macOS FSEvents recursive directory watcher.

use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};

type UWFSEventCb = extern "C" fn(*mut c_void, *const c_char);

extern "C" {
    fn uw_macos_watch_dir(dir_path: *const c_char, cb: UWFSEventCb, ctx: *mut c_void)
        -> *mut c_void;
    fn uw_macos_unwatch_dir(watcher_ptr: *mut c_void);
}

struct WatcherCtx {
    base_dir: PathBuf,
    recursive: bool,
    on_event: Box<dyn Fn(&str) + Send + 'static>,
}

extern "C" fn fsevents_trampoline(ctx: *mut c_void, path_ptr: *const c_char) {
    if ctx.is_null() || path_ptr.is_null() {
        return;
    }
    let wctx = unsafe { &*(ctx as *const WatcherCtx) };
    let path_str = unsafe { CStr::from_ptr(path_ptr).to_string_lossy() };
    let p = Path::new(path_str.as_ref());
    let rel = if let Ok(stripped) = p.strip_prefix(&wctx.base_dir) {
        stripped.to_string_lossy().into_owned()
    } else if let Some(name) = p.file_name() {
        name.to_string_lossy().into_owned()
    } else {
        return;
    };
    if rel.is_empty() {
        return;
    }
    if !wctx.recursive && rel.contains('/') {
        return;
    }
    (wctx.on_event)(&rel);
}

pub struct DirWatcher {
    handle: *mut c_void,
    ctx: *mut WatcherCtx,
}

unsafe impl Send for DirWatcher {}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { uw_macos_unwatch_dir(self.handle) };
            self.handle = std::ptr::null_mut();
        }
        if !self.ctx.is_null() {
            unsafe { drop(Box::from_raw(self.ctx)) };
            self.ctx = std::ptr::null_mut();
        }
    }
}

pub fn watch_dir<F>(dir: PathBuf, recursive: bool, on_event: F) -> Option<DirWatcher>
where
    F: Fn(&str) + Send + 'static,
{
    let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    let c_dir = CString::new(canonical.to_string_lossy().as_bytes()).ok()?;
    let ctx = Box::into_raw(Box::new(WatcherCtx {
        base_dir: canonical,
        recursive,
        on_event: Box::new(on_event),
    }));
    let handle =
        unsafe { uw_macos_watch_dir(c_dir.as_ptr(), fsevents_trampoline, ctx as *mut c_void) };
    if handle.is_null() {
        unsafe { drop(Box::from_raw(ctx)) };
        return None;
    }
    Some(DirWatcher { handle, ctx })
}
