//! Cross-platform Unix process, single-instance lock, external URL launcher,
//! listening TCP port scanner, and launch-at-login helpers for macOS & Linux.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::utils::home_dir;

const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;
const EPERM: i32 = 1;
const SIGKILL: i32 = 9;

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn getppid() -> i32;
    fn flock(fd: i32, operation: i32) -> i32;
    fn setpgid(pid: i32, pgid: i32) -> i32;
}

#[cfg(target_os = "macos")]
extern "C" {
    fn __error() -> *mut i32;
}

#[cfg(target_os = "linux")]
extern "C" {
    fn __errno_location() -> *mut i32;
}

fn last_errno() -> i32 {
    #[cfg(target_os = "macos")]
    unsafe {
        *__error()
    }
    #[cfg(target_os = "linux")]
    unsafe {
        *__errno_location()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        0
    }
}

pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let rc = unsafe { kill(pid as i32, 0) };
    rc == 0 || last_errno() == EPERM
}

pub fn get_parent_pid() -> u32 {
    let ppid = unsafe { getppid() };
    if ppid > 0 {
        ppid as u32
    } else {
        0
    }
}

pub fn attach_parent_console() {
    // Unix processes inherit stdout/stderr directly from the parent terminal.
}

#[derive(Clone, Debug, Default)]
pub struct CmdOutput {
    pub ok: bool,
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

fn quote_for_sh(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    if arg
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':' | b'='))
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// RAII process-group guard on Unix: places the child in its own process group (`setpgid(0, 0)`)
/// and kills `-pgid` with `SIGKILL` on `terminate()` / `Drop`, ensuring no grandchildren survive.
pub struct JobProcessGuard {
    pgid: i32,
}

impl JobProcessGuard {
    pub fn attach(child: &Child) -> Self {
        let pid = child.id() as i32;
        if pid > 0 {
            let _ = unsafe { setpgid(pid, pid) };
        }
        Self { pgid: pid }
    }

    pub fn terminate(&mut self) {
        if self.pgid > 0 {
            unsafe {
                kill(-self.pgid, SIGKILL);
                kill(self.pgid, SIGKILL);
            }
            self.pgid = 0;
        }
    }
}

impl Drop for JobProcessGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn configure_process_group(cmd: &mut Command) {
    // SAFETY: `setpgid` is async-signal-safe per POSIX.
    unsafe {
        cmd.pre_exec(|| {
            let _ = setpgid(0, 0);
            Ok(())
        });
    }
}

pub fn spawn_in_job(cmd: &mut Command) -> std::io::Result<(Child, JobProcessGuard)> {
    configure_process_group(cmd);
    let child = cmd.spawn()?;
    let job = JobProcessGuard::attach(&child);
    Ok((child, job))
}

pub fn spawn_hidden_command(
    exe: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    env_overrides: &[(&str, &str)],
    use_shell: bool,
) -> std::io::Result<Child> {
    let mut cmd = if use_shell {
        let mut line = quote_for_sh(&exe.to_string_lossy());
        for arg in args {
            line.push(' ');
            line.push_str(&quote_for_sh(arg));
        }
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(line);
        c
    } else {
        let mut c = Command::new(exe);
        c.args(args);
        c
    };

    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in env_overrides {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_process_group(&mut cmd);
    cmd.spawn()
}

pub fn run_hidden_cmd(
    exe: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    env_overrides: &[(&str, &str)],
    timeout_ms: u32,
    use_shell: bool,
) -> CmdOutput {
    let mut child = match spawn_hidden_command(exe, args, cwd, env_overrides, use_shell) {
        Ok(c) => c,
        Err(e) => {
            return CmdOutput {
                ok: false,
                status: None,
                stdout: String::new(),
                stderr: e.to_string(),
                timed_out: false,
            };
        }
    };
    let mut job = JobProcessGuard::attach(&child);

    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
    if let Some(mut stdout) = child.stdout.take() {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            let _ = out_tx.send(buf);
        });
    } else {
        let _ = out_tx.send(Vec::new());
    }

    let (err_tx, err_rx) = mpsc::channel::<Vec<u8>>();
    if let Some(mut stderr) = child.stderr.take() {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            let _ = err_tx.send(buf);
        });
    } else {
        let _ = err_tx.send(Vec::new());
    }

    let deadline = if timeout_ms > 0 {
        Some(Instant::now() + Duration::from_millis(timeout_ms as u64))
    } else {
        None
    };

    let mut timed_out = false;
    let mut sleep_ms = 2u64;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if let Some(dl) = deadline {
                    if Instant::now() >= dl {
                        timed_out = true;
                        job.terminate();
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                }
                thread::sleep(Duration::from_millis(sleep_ms));
                sleep_ms = (sleep_ms * 2).min(40);
            }
            Err(_) => break None,
        }
    };

    let mut stdout_bytes = out_rx.recv_timeout(Duration::from_millis(150)).ok();
    let mut stderr_bytes = err_rx.recv_timeout(Duration::from_millis(150)).ok();
    job.terminate();
    if stdout_bytes.is_none() {
        stdout_bytes = out_rx.recv_timeout(Duration::from_millis(200)).ok();
    }
    if stderr_bytes.is_none() {
        stderr_bytes = err_rx.recv_timeout(Duration::from_millis(200)).ok();
    }
    let code = status.and_then(|s| s.code());
    let ok = !timed_out && code == Some(0);

    CmdOutput {
        ok,
        status: code,
        stdout: String::from_utf8_lossy(&stdout_bytes.unwrap_or_default()).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes.unwrap_or_default()).into_owned(),
        timed_out,
    }
}

pub fn open_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    #[cfg(target_os = "macos")]
    if crate::platform::process::is_allowed_macos_privacy_security_url(trimmed) {
        return Command::new("/usr/bin/open")
            .arg(trimmed)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            || Command::new("/usr/bin/open")
                .arg(crate::platform::process::MACOS_PRIVACY_SECURITY_FALLBACK_URL)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
    }
    if !crate::platform::process::is_allowed_unix_external_url(trimmed, false) {
        return false;
    }

    #[cfg(target_os = "macos")]
    let launcher = "/usr/bin/open";
    #[cfg(not(target_os = "macos"))]
    let launcher = "xdg-open";

    Command::new(launcher)
        .arg(trimmed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(test)]
#[test]
fn unix_open_external_url_blocks_disallowed_schemes() {
    for blocked in [
        "",
        "file:///etc/passwd",
        "javascript:alert(1)",
        crate::platform::process::MACOS_PRIVACY_SECURITY_FALLBACK_URL,
        "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?extra",
        "https://example.com/has space",
    ] {
        assert!(!open_external_url(blocked));
    }
    #[cfg(not(target_os = "macos"))]
    assert!(!open_external_url(
        crate::platform::process::MACOS_PRIVACY_SECURITY_URL
    ));
}

#[cfg(not(target_os = "macos"))]
fn resolve_linux_autostart_exec(exe_path: &Path, appimage_env: Option<&str>) -> PathBuf {
    appimage_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| exe_path.to_path_buf())
}

pub fn temporary_mac_copy(path: &Path) -> bool {
    path.strip_prefix("/Volumes").ok().and_then(|p| p.iter().next())
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "Usage Watch" || name.starts_with("Usage Watch "))
        || path.components().any(|part| part.as_os_str() == "AppTranslocation")
        || path.starts_with(home_dir().join("Downloads"))
}

#[cfg(test)]
#[test]
fn mac_login_uses_installed_copy() {
    for path in [
        "/Volumes/Usage Watch",
        "/Volumes/Usage Watch 1.6.4 Installer",
        "/Volumes/Usage Watch 1.6.4 Installer 1",
        "/private/var/folders/x/AppTranslocation/id/d",
    ] {
        assert!(temporary_mac_copy(&Path::new(path).join("UsageWatch.app/Contents/MacOS/UsageWatch")));
    }
    assert!(temporary_mac_copy(&home_dir().join("Downloads/UsageWatch.app/Contents/MacOS/UsageWatch")));
    assert!(!temporary_mac_copy(Path::new("/Applications/UsageWatch.app/Contents/MacOS/UsageWatch")));
}

pub fn set_launch_at_login(enabled: bool, exe_path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let plist_dir = home_dir().join("Library").join("LaunchAgents");
        let plist_path = plist_dir.join("com.usagewatch.app.plist");
        if !enabled {
            let _ = fs::remove_file(&plist_path);
            return true;
        }
        if temporary_mac_copy(exe_path) || !exe_path.ends_with("Contents/MacOS/UsageWatch") {
            return false;
        }
        if fs::create_dir_all(&plist_dir).is_err() {
            return false;
        }
        let exe_escaped = exe_path
            .to_string_lossy()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.usagewatch.app</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <false/>
</dict>
</plist>
"#,
            exe_escaped
        );
        fs::read_to_string(&plist_path).ok().as_deref() == Some(plist.as_str())
            || fs::write(&plist_path, plist.as_bytes()).is_ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let autostart_dir = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".config"))
            .join("autostart");
        let desktop_path = autostart_dir.join("usage-watch.desktop");
        if !enabled {
            let _ = fs::remove_file(&desktop_path);
            return true;
        }
        if fs::create_dir_all(&autostart_dir).is_err() {
            return false;
        }
        let appimage_env = std::env::var("APPIMAGE").ok();
        let launch_exe = resolve_linux_autostart_exec(exe_path, appimage_env.as_deref());
        let exe_str = launch_exe.to_string_lossy();
        let exec_line = if exe_str.contains(' ') {
            format!("\"{}\"", exe_str.replace('"', "\\\""))
        } else {
            exe_str.into_owned()
        };
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Usage Watch\nComment=Track AI usage limits and reset times\nExec={}\nIcon=usage-watch\nTerminal=false\nCategories=Utility;\nX-GNOME-Autostart-enabled=true\n",
            exec_line
        );
        fs::write(&desktop_path, entry.as_bytes()).is_ok()
    }
}

#[cfg(target_os = "linux")]
pub fn get_listening_tcp_port_pids() -> Option<HashMap<u16, Vec<u32>>> {
    let mut inode_to_port: HashMap<u64, u16> = HashMap::new();
    let mut any_ok = false;

    for proc_file in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = fs::read_to_string(proc_file) else {
            continue;
        };
        any_ok = true;
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                continue;
            }
            // State 0A == TCP_LISTEN
            if cols[3] != "0A" {
                continue;
            }
            let Some((_, port_hex)) = cols[1].rsplit_once(':') else {
                continue;
            };
            let Ok(port) = u16::from_str_radix(port_hex, 16) else {
                continue;
            };
            let Ok(inode) = cols[9].parse::<u64>() else {
                continue;
            };
            if port > 0 && inode > 0 {
                inode_to_port.insert(inode, port);
            }
        }
    }

    if !any_ok {
        return None;
    }
    let mut out: HashMap<u16, Vec<u32>> = HashMap::new();
    if inode_to_port.is_empty() {
        return Some(out);
    }

    let mut resolved_inodes = 0usize;
    let target_inodes = inode_to_port.len();
    if let Ok(proc_entries) = fs::read_dir("/proc") {
        'proc_loop: for entry in proc_entries.flatten() {
            let name = entry.file_name();
            let Some(pid_str) = name.to_str() else {
                continue;
            };
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            let fd_dir = entry.path().join("fd");
            let Ok(fds) = fs::read_dir(&fd_dir) else {
                continue;
            };
            for fd in fds.flatten() {
                let Ok(target) = fs::read_link(fd.path()) else {
                    continue;
                };
                let t_str = target.to_string_lossy();
                if let Some(inner) = t_str
                    .strip_prefix("socket:[")
                    .and_then(|s| s.strip_suffix(']'))
                {
                    if let Ok(inode) = inner.parse::<u64>() {
                        if let Some(&port) = inode_to_port.get(&inode) {
                            let list = out.entry(port).or_default();
                            if !list.contains(&pid) {
                                list.push(pid);
                            }
                            resolved_inodes += 1;
                            if resolved_inodes >= target_inodes {
                                break 'proc_loop;
                            }
                        }
                    }
                }
            }
        }
    }
    Some(out)
}

#[cfg(target_os = "macos")]
pub fn get_listening_tcp_port_pids() -> Option<HashMap<u16, Vec<u32>>> {
    let out = run_hidden_cmd(
        Path::new("/usr/sbin/lsof"),
        &["-nP", "-iTCP", "-sTCP:LISTEN", "-F", "pn"],
        None,
        &[],
        2500,
        false,
    );
    if !out.ok && out.stdout.is_empty() {
        return None;
    }
    let mut map: HashMap<u16, Vec<u32>> = HashMap::new();
    let mut current_pid: u32 = 0;
    for line in out.stdout.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            current_pid = rest.trim().parse::<u32>().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix('n') {
            if current_pid == 0 {
                continue;
            }
            if let Some((_, port_s)) = rest.rsplit_once(':') {
                let digits: String = port_s
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(port) = digits.parse::<u16>() {
                    if port > 0 {
                        let list = map.entry(port).or_default();
                        if !list.contains(&current_pid) {
                            list.push(current_pid);
                        }
                    }
                }
            }
        }
    }
    Some(map)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn get_listening_tcp_port_pids() -> Option<HashMap<u16, Vec<u32>>> {
    None
}

#[cfg(target_os = "linux")]
pub fn find_processes_matching(name_substr: &str) -> Vec<(u32, String)> {
    let needle = name_substr.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut results = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return results;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let Ok(raw) = fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let cmdline: String = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        if cmdline.to_ascii_lowercase().contains(&needle) {
            results.push((pid, cmdline));
        }
    }
    results
}

#[cfg(not(target_os = "linux"))]
pub fn find_processes_matching(name_substr: &str) -> Vec<(u32, String)> {
    let needle = name_substr.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let out = run_hidden_cmd(
        Path::new("/bin/ps"),
        &["-axo", "pid=,command="],
        None,
        &[],
        2500,
        false,
    );
    if !out.ok {
        return Vec::new();
    }
    let mut results = Vec::new();
    for line in out.stdout.lines() {
        let trimmed = line.trim_start();
        let Some((pid_s, cmd)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let Ok(pid) = pid_s.parse::<u32>() else {
            continue;
        };
        let cmd_trimmed = cmd.trim();
        if cmd_trimmed.to_ascii_lowercase().contains(&needle) {
            results.push((pid, cmd_trimmed.to_string()));
        }
    }
    results
}

// ---------------------------------------------------------------------------
// Single-Instance Lock + Unix Domain Socket Activation
// ---------------------------------------------------------------------------

static ACTIVATE_CALLBACK: OnceLock<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>> = OnceLock::new();

pub fn register_activate_callback(cb: Arc<dyn Fn() + Send + Sync>) {
    let slot = ACTIVATE_CALLBACK.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = slot.lock() {
        *g = Some(cb);
    }
}

fn lock_paths(name: &str) -> (PathBuf, PathBuf) {
    let clean: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let dir = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| std::env::temp_dir());
    (
        dir.join(format!("{}.lock", clean)),
        dir.join(format!("{}.sock", clean)),
    )
}

pub struct SingleInstanceGuard {
    _lock_file: File,
    sock_path: PathBuf,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.sock_path);
    }
}

pub fn acquire_single_instance_lock(name: &str) -> Option<SingleInstanceGuard> {
    let (lock_path, sock_path) = lock_paths(name);
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .ok()?;
    let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
    if rc != 0 {
        return None;
    }

    let _ = fs::remove_file(&sock_path);
    if let Ok(listener) = UnixListener::bind(&sock_path) {
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut buf = [0u8; 32];
                let _ = s.read(&mut buf);
                if let Some(slot) = ACTIVATE_CALLBACK.get() {
                    if let Ok(g) = slot.lock() {
                        if let Some(ref cb) = *g {
                            cb();
                        }
                    }
                }
            }
        });
    }

    Some(SingleInstanceGuard {
        _lock_file: file,
        sock_path,
    })
}

pub fn notify_existing_instance(name: &str, _msg: u32) -> bool {
    let (_, sock_path) = lock_paths(name);
    if let Ok(mut stream) = UnixStream::connect(&sock_path) {
        let _ = stream.write_all(b"ACTIVATE\n");
        return true;
    }
    false
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn linux_autostart_prefers_appimage_over_mount_exe() {
        let mount_exe = Path::new("/tmp/.mount_UsageW1234/usr/bin/UsageWatch");
        let appimage = "/home/user/Applications/UsageWatch-linux-x86_64.AppImage";

        assert_eq!(
            resolve_linux_autostart_exec(mount_exe, Some(appimage)),
            PathBuf::from(appimage)
        );
        assert_eq!(
            resolve_linux_autostart_exec(mount_exe, Some("  /opt/UsageWatch.AppImage  ")),
            PathBuf::from("/opt/UsageWatch.AppImage")
        );
        assert_eq!(
            resolve_linux_autostart_exec(mount_exe, Some("   ")),
            mount_exe.to_path_buf()
        );
        assert_eq!(
            resolve_linux_autostart_exec(mount_exe, None),
            mount_exe.to_path_buf()
        );
    }
}
