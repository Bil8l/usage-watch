#[cfg(windows)]
pub use crate::win32::process::{
    acquire_single_instance_lock, attach_parent_console, find_processes_matching,
    get_listening_tcp_port_pids, get_parent_pid, is_pid_alive, notify_existing_instance,
    open_external_url, run_hidden_cmd, set_launch_at_login, spawn_hidden_command, CmdOutput,
    SingleInstanceGuard,
};

#[cfg(not(windows))]
pub use crate::platform::unix::process::{
    acquire_single_instance_lock, attach_parent_console, find_processes_matching,
    get_listening_tcp_port_pids, get_parent_pid, is_pid_alive, notify_existing_instance,
    open_external_url, register_activate_callback, run_hidden_cmd, set_launch_at_login,
    spawn_hidden_command, CmdOutput, SingleInstanceGuard,
};
