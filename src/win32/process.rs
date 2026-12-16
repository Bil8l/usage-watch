use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PROCESS_TERMINATE: u32 = 0x0001;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const STILL_ACTIVE: u32 = 259;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_ALREADY_EXISTS: u32 = 183;
const WAIT_TIMEOUT: u32 = 0x0000_0102;
const INFINITE: u32 = 0xFFFF_FFFF;
const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const SW_SHOWNORMAL: i32 = 1;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;
const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005u32 as i32;

const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;
const HKEY_CURRENT_USER: *mut c_void = (0x8000_0001u32 as i32 as isize) as *mut c_void;
const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[repr(C)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32)
        -> *mut c_void;
    fn GetExitCodeProcess(h_process: *mut c_void, lp_exit_code: *mut u32) -> i32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn GetLastError() -> u32;
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn AttachConsole(dw_process_id: u32) -> i32;
    fn CreateMutexW(
        lp_mutex_attributes: *const c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn GetCurrentProcessId() -> u32;
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
    fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
    fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(
        h_job: *mut c_void,
        job_object_info_class: u32,
        lp_job_object_info: *const c_void,
        cb_job_object_info_length: u32,
    ) -> i32;
    fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
    fn TerminateJobObject(h_job: *mut c_void, u_exit_code: u32) -> i32;
    fn TerminateProcess(h_process: *mut c_void, u_exit_code: u32) -> i32;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process_handle: *mut c_void,
        process_information_class: u32,
        process_information: *mut c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegCreateKeyExW(
        h_key: *mut c_void,
        lp_sub_key: *const u16,
        reserved: u32,
        lp_class: *const u16,
        dw_options: u32,
        sam_desired: u32,
        lp_security_attributes: *const c_void,
        phk_result: *mut *mut c_void,
        lpdw_disposition: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        h_key: *mut c_void,
        lp_value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        lp_data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegDeleteValueW(h_key: *mut c_void, lp_value_name: *const u16) -> i32;
    fn RegCloseKey(h_key: isize) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: *mut c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

#[link(name = "user32")]
extern "system" {
    fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> *mut c_void;
    fn PostMessageW(h_wnd: isize, msg: u32, w_param: usize, l_param: isize) -> i32;
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(
        p_tcp_table: *mut c_void,
        pdw_size: *mut u32,
        b_order: i32,
        ul_af: u32,
        table_class: u32,
        reserved: u32,
    ) -> u32;
}

#[repr(C)]
struct MibTcpRowOwnerPid {
    dw_state: u32,
    dw_local_addr: u32,
    dw_local_port: u32,
    dw_remote_addr: u32,
    dw_remote_port: u32,
    dw_owning_pid: u32,
}

#[repr(C)]
struct MibTcp6RowOwnerPid {
    uc_local_addr: [u8; 16],
    dw_local_scope_id: u32,
    dw_local_port: u32,
    uc_remote_addr: [u8; 16],
    dw_remote_scope_id: u32,
    dw_remote_port: u32,
    dw_state: u32,
    dw_owning_pid: u32,
}

/// Fast (<0.3ms) snapshot of all currently-listening IPv4 + IPv6 TCP ports mapped to owning PIDs.
/// Eliminates multi-second loopback TCP connect hangs against dead or recycled-PID daemon hub files.
pub fn get_listening_tcp_port_pids() -> Option<HashMap<u16, Vec<u32>>> {
    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    const TCP_TABLE_OWNER_PID_LISTENER: u32 = 3;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    let mut out: HashMap<u16, Vec<u32>> = HashMap::new();
    let mut any_ok = false;

    for (af, row_size, is_v6) in [
        (AF_INET, std::mem::size_of::<MibTcpRowOwnerPid>(), false),
        (AF_INET6, std::mem::size_of::<MibTcp6RowOwnerPid>(), true),
    ] {
        let mut size: u32 = 0;
        let rc0 = unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut size,
                0,
                af,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if rc0 != ERROR_INSUFFICIENT_BUFFER || size < 4 {
            continue;
        }
        // Add headroom in case a few sockets open between sizing and query.
        let mut buf = vec![0u8; size as usize + row_size * 8];
        let mut actual_size = buf.len() as u32;
        let rc = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr() as *mut c_void,
                &mut actual_size,
                0,
                af,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if rc != 0 {
            continue;
        }
        any_ok = true;
        let num_entries = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let max_fit = (buf.len().saturating_sub(4)) / row_size;
        let count = num_entries.min(max_fit);
        for i in 0..count {
            let offset = 4 + i * row_size;
            let (port_raw, pid) = unsafe {
                if !is_v6 {
                    let row = std::ptr::read_unaligned(buf.as_ptr().add(offset) as *const MibTcpRowOwnerPid);
                    (row.dw_local_port, row.dw_owning_pid)
                } else {
                    let row = std::ptr::read_unaligned(buf.as_ptr().add(offset) as *const MibTcp6RowOwnerPid);
                    (row.dw_local_port, row.dw_owning_pid)
                }
            };
            let port = u16::from_be((port_raw & 0xFFFF) as u16);
            if port > 0 && pid > 0 {
                let entry = out.entry(port).or_default();
                if !entry.contains(&pid) {
                    entry.push(pid);
                }
            }
        }
    }

    if any_ok { Some(out) } else { None }
}

struct HandleGuard(*mut c_void);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    let _guard = HandleGuard(h);
    let mut exit_code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(h, &mut exit_code) };
    ok != 0 && exit_code == STILL_ACTIVE
}

#[derive(Clone, Debug, Default)]
pub struct CmdOutput {
    pub ok: bool,
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

fn quote_for_cmd(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    let needs_quote = arg
        .chars()
        .any(|c| matches!(c, ' ' | '\t' | '"' | '&' | '|' | '<' | '>' | '^' | '(' | ')' | '%'));
    if !needs_quote {
        return arg.to_string();
    }
    let escaped = arg.replace('"', "\"\"");
    format!("\"{}\"", escaped)
}

pub fn spawn_hidden_command(
    exe: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    env_overrides: &[(&str, &str)],
    use_cmd_shell: bool,
) -> std::io::Result<Child> {
    let mut cmd = if use_cmd_shell {
        let mut c = Command::new("cmd.exe");
        let mut inner = quote_for_cmd(&exe.to_string_lossy());
        for arg in args {
            inner.push(' ');
            inner.push_str(&quote_for_cmd(arg));
        }
        c.arg("/d")
            .arg("/s")
            .arg("/c")
            .raw_arg(format!("\"{}\"", inner));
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
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    cmd.spawn()
}

/// RAII Win32 Job Object guard (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) ensuring a spawned
/// child AND its entire descendant process tree (e.g. `cmd.exe` -> `node`, `agy` -> `uvx`/`python`/MCPs)
/// are atomically terminated on timeout, completion, drop, or parent crash.
pub struct JobProcessGuard {
    job_handle: *mut c_void,
    root_pid: u32,
    assigned: bool,
}

unsafe impl Send for JobProcessGuard {}

fn terminate_process_tree_fallback(root_pid: u32) {
    if root_pid == 0 {
        return;
    }
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return;
    }
    let _snap_guard = HandleGuard(snap);

    let mut pairs: Vec<(u32, u32)> = Vec::new();
    let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
    entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
    if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
        loop {
            pairs.push((entry.th32_process_id, entry.th32_parent_process_id));
            if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                break;
            }
        }
    }

    let mut to_kill: Vec<u32> = vec![root_pid];
    let mut idx = 0usize;
    while idx < to_kill.len() {
        let parent = to_kill[idx];
        idx += 1;
        for &(pid, ppid) in &pairs {
            if ppid == parent && pid != 0 && !to_kill.contains(&pid) {
                to_kill.push(pid);
            }
        }
    }

    // Kill descendants first (bottom-up), then root.
    for pid in to_kill.into_iter().rev() {
        let h = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        if !h.is_null() {
            let _g = HandleGuard(h);
            unsafe {
                TerminateProcess(h, 1);
            }
        }
    }
}

impl JobProcessGuard {
    pub fn attach(child: &Child) -> Self {
        let root_pid = child.id();
        let h_job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if h_job.is_null() {
            return Self {
                job_handle: std::ptr::null_mut(),
                root_pid,
                assigned: false,
            };
        }

        let mut info: JobObjectExtendedLimitInformation = unsafe { std::mem::zeroed() };
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set_ok = unsafe {
            SetInformationJobObject(
                h_job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                &info as *const JobObjectExtendedLimitInformation as *const c_void,
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if set_ok == 0 {
            unsafe {
                CloseHandle(h_job);
            }
            return Self {
                job_handle: std::ptr::null_mut(),
                root_pid,
                assigned: false,
            };
        }

        let assign_ok = unsafe {
            AssignProcessToJobObject(h_job, child.as_raw_handle() as *mut c_void)
        };
        if assign_ok == 0 {
            unsafe {
                CloseHandle(h_job);
            }
            return Self {
                job_handle: std::ptr::null_mut(),
                root_pid,
                assigned: false,
            };
        }

        Self {
            job_handle: h_job,
            root_pid,
            assigned: true,
        }
    }

    pub fn terminate(&mut self) {
        if self.assigned && !self.job_handle.is_null() {
            unsafe {
                TerminateJobObject(self.job_handle, 1);
                CloseHandle(self.job_handle);
            }
            self.job_handle = std::ptr::null_mut();
            self.assigned = false;
            self.root_pid = 0;
        } else {
            if !self.job_handle.is_null() {
                unsafe {
                    CloseHandle(self.job_handle);
                }
                self.job_handle = std::ptr::null_mut();
            }
            if self.root_pid != 0 {
                terminate_process_tree_fallback(self.root_pid);
                self.root_pid = 0;
            }
        }
    }
}

impl Drop for JobProcessGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Spawns `cmd` with `CREATE_NO_WINDOW` and binds it to a Win32 `JobProcessGuard` so the
/// entire child + grandchild tree is atomically killed on drop or `terminate()`.
pub fn spawn_in_job(cmd: &mut Command) -> std::io::Result<(Child, JobProcessGuard)> {
    cmd.creation_flags(CREATE_NO_WINDOW);
    let child = cmd.spawn()?;
    let job = JobProcessGuard::attach(&child);
    Ok((child, job))
}

pub fn run_hidden_cmd(
    exe: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    env_overrides: &[(&str, &str)],
    timeout_ms: u32,
    use_cmd_shell: bool,
) -> CmdOutput {
    let mut child = match spawn_hidden_command(exe, args, cwd, env_overrides, use_cmd_shell) {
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

    let wait_ms = if timeout_ms == 0 {
        INFINITE
    } else {
        timeout_ms
    };
    let wait_res = unsafe { WaitForSingleObject(child.as_raw_handle() as *mut c_void, wait_ms) };

    if wait_res == WAIT_TIMEOUT {
        // Atomically terminate the entire Job tree (child + all MCP/console grandchildren)
        // so inherited pipe write handles close immediately and reader threads exit cleanly.
        job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        let stdout_bytes = out_rx
            .recv_timeout(Duration::from_millis(200))
            .unwrap_or_default();
        let stderr_bytes = err_rx
            .recv_timeout(Duration::from_millis(200))
            .unwrap_or_default();
        return CmdOutput {
            ok: false,
            status: None,
            stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            timed_out: true,
        };
    }

    let exit_status = child.wait().ok();
    // Fast drain first; if any stray grandchild kept stdout/stderr open past parent exit,
    // terminate the Job tree immediately instead of stalling for 4s or leaking reader threads.
    let mut stdout_bytes = out_rx.recv_timeout(Duration::from_millis(150)).ok();
    let mut stderr_bytes = err_rx.recv_timeout(Duration::from_millis(150)).ok();
    job.terminate();
    if stdout_bytes.is_none() {
        stdout_bytes = out_rx.recv_timeout(Duration::from_millis(250)).ok();
    }
    if stderr_bytes.is_none() {
        stderr_bytes = err_rx.recv_timeout(Duration::from_millis(250)).ok();
    }

    CmdOutput {
        ok: exit_status.map(|s| s.success()).unwrap_or(false),
        status: exit_status.and_then(|s| s.code()),
        stdout: String::from_utf8_lossy(&stdout_bytes.unwrap_or_default()).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes.unwrap_or_default()).into_owned(),
        timed_out: false,
    }
}

pub fn open_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("https://") {
        return false;
    }
    let op_w = to_wide("open");
    let url_w = to_wide(trimmed);
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op_w.as_ptr(),
            url_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    rc > 32
}

pub fn set_launch_at_login(enabled: bool, exe_path: &Path) -> bool {
    let subkey_w = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name_w = to_wide("UsageWatch");
    let mut h_key: *mut c_void = std::ptr::null_mut();
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut h_key,
            std::ptr::null_mut(),
        )
    };
    if rc != 0 || h_key.is_null() {
        return false;
    }

    let legacy_electron_w = to_wide("electron.app.Usage Watch");
    let ok = if enabled {
        let clean = crate::utils::strip_win_extended_prefix(&exe_path.to_string_lossy()).to_string();
        let val_str = format!("\"{}\"", clean);
        let val_w = to_wide(&val_str);
        let set_rc = unsafe {
            let _ = RegDeleteValueW(h_key, legacy_electron_w.as_ptr());
            RegSetValueExW(
                h_key,
                value_name_w.as_ptr(),
                0,
                REG_SZ,
                val_w.as_ptr() as *const u8,
                (val_w.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        set_rc == 0
    } else {
        let del_rc = unsafe {
            let _ = RegDeleteValueW(h_key, legacy_electron_w.as_ptr());
            RegDeleteValueW(h_key, value_name_w.as_ptr())
        };
        del_rc == 0 || del_rc == ERROR_FILE_NOT_FOUND as i32
    };

    unsafe {
        RegCloseKey(h_key as isize);
    }
    ok
}

fn wide_buf_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Reads a process's command line directly in-process via `ntdll!NtQueryInformationProcess`
/// (`ProcessCommandLineInformation = 60`, supported since Windows 8.1) — zero `powershell.exe` / WMI overhead.
pub fn query_process_command_line(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return None;
    }
    let _guard = HandleGuard(h);

    let mut buf_len: usize = 4096;
    for _ in 0..2 {
        let mut buf = vec![0u8; buf_len];
        let mut ret_len: u32 = 0;
        let status = unsafe {
            NtQueryInformationProcess(
                h,
                PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut ret_len,
            )
        };
        if status >= 0 {
            if buf.len() < std::mem::size_of::<UnicodeString>() {
                return None;
            }
            let us = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const UnicodeString) };
            let byte_len = us.length as usize;
            if us.buffer.is_null() || byte_len == 0 {
                return None;
            }
            let base = buf.as_ptr() as usize;
            let end = base + buf.len();
            let ptr = us.buffer as usize;
            if ptr < base || ptr + byte_len > end || byte_len % 2 != 0 {
                return None;
            }
            let u16_count = byte_len / 2;
            let mut wide = Vec::with_capacity(u16_count);
            for i in 0..u16_count {
                let off = (ptr - base) + i * 2;
                wide.push(u16::from_ne_bytes([buf[off], buf[off + 1]]));
            }
            let s = String::from_utf16_lossy(&wide);
            return Some(s.trim_end_matches('\0').to_string());
        }
        if matches!(
            status,
            STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW
        ) && (ret_len as usize) > buf_len
            && (ret_len as usize) <= 128 * 1024
        {
            buf_len = ret_len as usize + 64;
            continue;
        }
        return None;
    }
    None
}

pub fn find_processes_matching(name_substr: &str) -> Vec<(u32, String)> {
    let needle = name_substr.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }

    // Fast path: Toolhelp32 process snapshot + native NtQueryInformationProcess (zero PowerShell/WMI!).
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let _snap_guard = HandleGuard(snap);

    let mut matched: Vec<(u32, String)> = Vec::new();
    let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
    entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;

    if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
        loop {
            let exe_name = wide_buf_to_string(&entry.sz_exe_file);
            if exe_name.to_ascii_lowercase().contains(&needle) {
                matched.push((entry.th32_process_id, exe_name));
            }
            if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                break;
            }
        }
    }

    if matched.is_empty() {
        return Vec::new();
    }

    matched
        .into_iter()
        .map(|(pid, exe_name)| {
            let cmdline = query_process_command_line(pid)
                .filter(|s| !s.is_empty())
                .unwrap_or(exe_name);
            (pid, cmdline)
        })
        .collect()
}

pub fn attach_parent_console() {
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub struct SingleInstanceGuard {
    handle: *mut c_void,
}

unsafe impl Send for SingleInstanceGuard {}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

pub fn acquire_single_instance_lock(name: &str) -> Option<SingleInstanceGuard> {
    if name.is_empty() {
        return None;
    }
    let name_w = to_wide(name);
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name_w.as_ptr()) };
    if h.is_null() {
        return None;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(h);
        }
        return None;
    }
    Some(SingleInstanceGuard { handle: h })
}

pub fn notify_existing_instance(class_name: &str, msg: u32) -> bool {
    if class_name.is_empty() {
        return false;
    }
    let cls_w = to_wide(class_name);
    let hwnd = unsafe { FindWindowW(cls_w.as_ptr(), std::ptr::null()) };
    if hwnd.is_null() {
        return false;
    }
    unsafe { PostMessageW(hwnd as isize, msg, 0, 0) != 0 }
}

pub fn get_parent_pid() -> u32 {
    let my_pid = unsafe { GetCurrentProcessId() };
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return 0;
    }
    let _guard = HandleGuard(snap);

    let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
    entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
    if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
        loop {
            if entry.th32_process_id == my_pid {
                return entry.th32_parent_process_id;
            }
            if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                break;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_and_parent_pid() {
        let my_pid = std::process::id();
        assert!(is_pid_alive(my_pid));
        assert!(!is_pid_alive(0));
        assert!(get_parent_pid() > 0);
    }

    #[test]
    fn single_instance_lock_exclusivity() {
        let lock_name = format!("Local\\UsageWatchTest_{}", crate::win32::crypto::random_uuid_v4());
        let g1 = acquire_single_instance_lock(&lock_name).expect("first lock succeeds");
        assert!(
            acquire_single_instance_lock(&lock_name).is_none(),
            "second lock must fail while first is held"
        );
        drop(g1);
        let g2 = acquire_single_instance_lock(&lock_name).expect("lock succeeds after drop");
        drop(g2);
    }

    #[test]
    fn run_hidden_cmd_direct_and_shell() {
        let out = run_hidden_cmd(
            Path::new("cmd.exe"),
            &["/c", "echo hello-direct"],
            None,
            &[],
            5000,
            false,
        );
        assert!(out.ok);
        assert_eq!(out.status, Some(0));
        assert!(!out.timed_out);
        assert!(out.stdout.contains("hello-direct"));

        let out2 = run_hidden_cmd(
            Path::new("echo"),
            &["hello-shell"],
            None,
            &[],
            5000,
            true,
        );
        assert!(out2.ok);
        assert!(out2.stdout.contains("hello-shell"));
    }

    #[test]
    fn find_processes_fast_negative_path() {
        let none = find_processes_matching("definitely_nonexistent_process_xyz_998877");
        assert!(none.is_empty());
    }

    #[test]
    fn native_command_line_query_and_job_object_cleanup() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<JobObjectExtendedLimitInformation>(), 144);

        let my_pid = std::process::id();
        let cmdline = query_process_command_line(my_pid).expect("native command line query");
        assert!(!cmdline.is_empty());

        // Spawn cmd.exe -> nested ping grandchild and verify JobProcessGuard kills the entire tree.
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (mut child, mut job) = spawn_in_job(&mut cmd).expect("spawn_in_job");
        let root_pid = child.id();
        thread::sleep(Duration::from_millis(250));

        // Capture any child PID spawned by cmd.exe (e.g. ping.exe)
        let child_pids = || -> Vec<u32> {
            let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
            if snap.is_null() || snap == INVALID_HANDLE_VALUE {
                return Vec::new();
            }
            let _g = HandleGuard(snap);
            let mut out = Vec::new();
            let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
            entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
            if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
                loop {
                    if entry.th32_parent_process_id == root_pid {
                        out.push(entry.th32_process_id);
                    }
                    if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                        break;
                    }
                }
            }
            out
        };

        let grandchildren = child_pids();
        job.terminate();
        let _ = child.wait();
        thread::sleep(Duration::from_millis(80));
        assert!(!is_pid_alive(root_pid), "root process must be dead");
        for gp in grandchildren {
            assert!(!is_pid_alive(gp), "grandchild pid {} must be killed by Job Object", gp);
        }
    }
}
