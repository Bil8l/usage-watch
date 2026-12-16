//! Self-Contained GitHub Releases App Updater
//!
//! Designed for portable single-file `UsageWatch.exe` (and compatible with Electron v1.4.0's
//! `USAGE_WATCH_UPDATED_TO` + `USAGE_WATCH_UPDATE_FOLDER` / `started` handshake so v1.4.0
//! Electron users auto-update seamlessly into the native Rust binary):
//! - Checks official GitHub Releases API (`releases/latest`) over strict HTTPS.
//! - Streams downloads with progress reporting and cancellation, validates binary magic +
//!   GitHub SHA-256 digest.
//! - Atomically replaces the running executable via a self-copied `updater.exe --apply-update`
//!   helper with backup, PID wait, retry swap, 20s startup monitor, and automatic rollback.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::json::Json;
use crate::json_obj;
use crate::platform::crypto::{random_bytes, sha256_file_hex};
use crate::platform::http::{download_to_file, json_request};
use crate::platform::process::{get_parent_pid, is_pid_alive};
use crate::time::now_ms;
use crate::utils::percent_encode_component;

const DEFAULT_OWNER: &str = "Bil8l";
const DEFAULT_REPO: &str = "usage-watch";
const MAX_REDIRECTS: u32 = 5;

const ALLOWED_DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

const APPIMAGE_MOUNT_ENV_VARS: &[&str] = &["APPIMAGE", "APPDIR", "ARGV0", "OWD"];

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Semver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

fn is_slug_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')
}

fn valid_slug_part(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(is_slug_char)
}

pub fn parse_repo_slug(repository: &str) -> (String, String) {
    let raw = repository.trim();
    if !raw.is_empty() {
        let lower = raw.to_ascii_lowercase();
        if let Some(pos) = lower.find("github.com") {
            let after = &raw[pos + "github.com".len()..];
            if let Some(rest) = after.strip_prefix('/').or_else(|| after.strip_prefix(':')) {
                let mut parts = rest.split('/');
                if let (Some(owner), Some(repo_part)) = (parts.next(), parts.next()) {
                    let repo_clean = repo_part
                        .split('#')
                        .next()
                        .unwrap_or(repo_part)
                        .split('?')
                        .next()
                        .unwrap_or(repo_part);
                    let repo_no_git = if repo_clean.len() > 4
                        && repo_clean[repo_clean.len() - 4..].eq_ignore_ascii_case(".git")
                    {
                        &repo_clean[..repo_clean.len() - 4]
                    } else {
                        repo_clean
                    };
                    if valid_slug_part(owner) && valid_slug_part(repo_no_git) {
                        return (owner.to_string(), repo_no_git.to_string());
                    }
                }
            }
        }

        if let Some((owner, repo)) = raw.split_once('/') {
            if !repo.contains('/') && valid_slug_part(owner) && valid_slug_part(repo) {
                return (owner.to_string(), repo.to_string());
            }
        }
    }

    (DEFAULT_OWNER.to_string(), DEFAULT_REPO.to_string())
}

pub fn parse_semver(raw: &str) -> Option<Semver> {
    let trimmed = raw.trim();
    let no_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let cleaned = no_v.split('+').next().unwrap_or(no_v);

    let (core, pre_str) = match cleaned.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (cleaned, None),
    };

    let mut nums = core.split('.');
    let major_s = nums.next()?;
    let minor_s = nums.next()?;
    let patch_s = nums.next()?;
    if nums.next().is_some() {
        return None;
    }
    if major_s.is_empty()
        || minor_s.is_empty()
        || patch_s.is_empty()
        || !major_s.bytes().all(|b| b.is_ascii_digit())
        || !minor_s.bytes().all(|b| b.is_ascii_digit())
        || !patch_s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }

    let major: u64 = major_s.parse().ok()?;
    let minor: u64 = minor_s.parse().ok()?;
    let patch: u64 = patch_s.parse().ok()?;

    let pre = if let Some(p) = pre_str {
        if p.is_empty()
            || !p
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return None;
        }
        p.split('.').map(str::to_string).collect()
    } else {
        Vec::new()
    };

    Some(Semver {
        major,
        minor,
        patch,
        pre,
    })
}

pub fn compare_semver(a: &str, b: &str) -> i32 {
    let (Some(pa), Some(pb)) = (parse_semver(a), parse_semver(b)) else {
        return 0;
    };

    if pa.major != pb.major {
        return if pa.major > pb.major { 1 } else { -1 };
    }
    if pa.minor != pb.minor {
        return if pa.minor > pb.minor { 1 } else { -1 };
    }
    if pa.patch != pb.patch {
        return if pa.patch > pb.patch { 1 } else { -1 };
    }

    if pa.pre.is_empty() && pb.pre.is_empty() {
        return 0;
    }
    if pa.pre.is_empty() {
        return 1;
    }
    if pb.pre.is_empty() {
        return -1;
    }

    let len = pa.pre.len().max(pb.pre.len());
    for i in 0..len {
        let x = pa.pre.get(i);
        let y = pb.pre.get(i);
        match (x, y) {
            (None, Some(_)) => return -1,
            (Some(_), None) => return 1,
            (Some(xs), Some(ys)) => {
                let x_num = !xs.is_empty() && xs.bytes().all(|b| b.is_ascii_digit());
                let y_num = !ys.is_empty() && ys.bytes().all(|b| b.is_ascii_digit());
                if x_num && y_num {
                    if let (Ok(xn), Ok(yn)) = (xs.parse::<u64>(), ys.parse::<u64>()) {
                        if xn != yn {
                            return if xn > yn { 1 } else { -1 };
                        }
                    }
                } else if xs != ys {
                    return if xs > ys { 1 } else { -1 };
                }
            }
            (None, None) => {}
        }
    }
    0
}

pub fn is_allowed_download_url(url_str: &str) -> bool {
    let trimmed = url_str.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if trimmed.len() < 9 || !trimmed[..8].eq_ignore_ascii_case("https://") {
        return false;
    }
    let after = &trimmed[8..];
    let auth_end = after
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(after.len());
    let authority = &after[..auth_end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host_raw = match authority.rsplit_once(':') {
        Some((h, port_str)) => {
            if port_str.is_empty() || port_str.parse::<u16>().is_err() {
                return false;
            }
            h
        }
        None => authority,
    };
    let host = host_raw.to_ascii_lowercase();
    if ALLOWED_DOWNLOAD_HOSTS.contains(&host.as_str()) {
        return true;
    }
    host.len() > ".githubusercontent.com".len() && host.ends_with(".githubusercontent.com")
}

pub fn extract_sha256_digest(digest: &str) -> Option<String> {
    let trimmed = digest.trim();
    if trimmed.len() != 7 + 64 {
        return None;
    }
    if !trimmed[..7].eq_ignore_ascii_case("sha256:") {
        return None;
    }
    let hex = &trimmed[7..];
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex.to_ascii_lowercase())
}

fn normalize_asset(a: &Json, kind: &str) -> Option<Json> {
    let url = a.get_str("browser_download_url")?;
    if !is_allowed_download_url(url) {
        return None;
    }
    let name = a.get_str("name").unwrap_or("");
    let size = a.get_i64("size").unwrap_or(0).max(0);
    let sha256 = a.get_str("digest").and_then(extract_sha256_digest);
    Some(json_obj! {
        "name" => name,
        "url" => url,
        "size" => size,
        "sha256" => sha256,
        "kind" => kind,
    })
}

pub fn select_release_asset_for_platform(
    release: &Json,
    runtime_mode: &str,
    target_os: &str,
    target_arch: &str,
) -> Option<Json> {
    let assets = release.get("assets")?.as_array()?;
    if assets.is_empty() {
        return None;
    }

    if target_os == "macos" {
        if runtime_mode == "macos-app" {
            let exact = assets.iter().find(|a| {
                let n = a.get_str("name").unwrap_or("").to_ascii_lowercase();
                n == "usagewatch-macos-app.zip"
            });
            if let Some(a) = exact {
                return normalize_asset(a, "macos-app-zip");
            }
        }
        let arch_tag = if target_arch == "aarch64" { "arm64" } else { "x86_64" };
        let bin = assets.iter().find(|a| {
            let n = a.get_str("name").unwrap_or("").to_ascii_lowercase();
            n == "usagewatch-macos-universal"
                || n == format!("usagewatch-macos-{}", arch_tag)
        });
        if let Some(a) = bin {
            return normalize_asset(a, "unix-bin");
        }
        let dmg = assets.iter().find(|a| {
            let n = a.get_str("name").unwrap_or("").to_ascii_lowercase();
            n.ends_with(".dmg")
        });
        return dmg.and_then(|a| normalize_asset(a, "dmg"));
    }

    if target_os == "linux" {
        let arch_tag = if target_arch == "aarch64" {
            "aarch64"
        } else {
            "x86_64"
        };
        if runtime_mode == "appimage" {
            let exact = assets.iter().find(|a| {
                let n = a.get_str("name").unwrap_or("").to_ascii_lowercase();
                n == format!("usagewatch-linux-{}.appimage", arch_tag)
            });
            if let Some(a) = exact {
                return normalize_asset(a, "appimage");
            }
            let fallback = assets.iter().find(|a| {
                let n = a.get_str("name").unwrap_or("").to_ascii_lowercase();
                n.contains("linux") && n.contains(arch_tag) && n.ends_with(".appimage")
            });
            return fallback.and_then(|a| normalize_asset(a, "appimage"));
        }
        let exact = assets.iter().find(|a| {
            let n = a.get_str("name").unwrap_or("").to_ascii_lowercase();
            n == format!("usagewatch-linux-{}", arch_tag)
        });
        if let Some(a) = exact {
            return normalize_asset(a, "unix-bin");
        }
        let fallback = assets.iter().find(|a| {
            let n = a.get_str("name").unwrap_or("").to_ascii_lowercase();
            n.contains("linux")
                && n.contains(arch_tag)
                && !n.ends_with(".appimage")
                && !n.ends_with(".deb")
                && !n.ends_with(".rpm")
                && !n.ends_with(".pkg.tar.zst")
                && !n.ends_with(".tar.gz")
                && !n.ends_with(".sha256")
        });
        return fallback.and_then(|a| normalize_asset(a, "unix-bin"));
    }

    let find_exe = || -> Option<Json> {
        if let Some(exact) = assets
            .iter()
            .find(|a| a.get_str("name").unwrap_or("").eq_ignore_ascii_case("UsageWatch.exe"))
        {
            return normalize_asset(exact, "exe");
        }
        let any_exe = assets.iter().find(|a| {
            let n = a.get_str("name").unwrap_or("").to_ascii_lowercase();
            n.ends_with(".exe") && !n.contains("setup") && !n.contains("installer")
        });
        any_exe.and_then(|a| normalize_asset(a, "exe"))
    };

    let find_asar = || -> Option<Json> {
        if let Some(exact) = assets.iter().find(|a| {
            let n = a.get_str("name").unwrap_or("");
            n.eq_ignore_ascii_case("app.asar") || n.eq_ignore_ascii_case("UsageWatch-app.asar")
        }) {
            return normalize_asset(exact, "asar");
        }
        let any_asar = assets
            .iter()
            .find(|a| a.get_str("name").unwrap_or("").to_ascii_lowercase().ends_with(".asar"));
        any_asar.and_then(|a| normalize_asset(a, "asar"))
    };

    if runtime_mode == "unpacked" {
        find_asar().or_else(find_exe)
    } else {
        find_exe().or_else(find_asar)
    }
}

pub fn select_release_asset(release: &Json, runtime_mode: &str) -> Option<Json> {
    let target_os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    select_release_asset_for_platform(release, runtime_mode, target_os, std::env::consts::ARCH)
}

pub fn summarize_release_notes(body: &str) -> String {
    if body.trim().is_empty() {
        return String::new();
    }
    let normalized = body.replace("\r\n", "\n");
    let joined: String = normalized
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("<!--"))
        .take(6)
        .collect::<Vec<_>>()
        .join("\n");
    joined.chars().take(420).collect()
}

fn is_valid_update_folder_name(folder: &str) -> bool {
    let Some(suffix) = folder.strip_prefix(".usage-watch-update-") else {
        return false;
    };
    suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn create_update_work_dir(target_dir: &Path) -> io::Result<PathBuf> {
    const ALNUM: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for _ in 0..32 {
        let rand = random_bytes(6);
        let mut suffix = String::with_capacity(6);
        for i in 0..6 {
            let b = rand.get(i).copied().unwrap_or(i as u8);
            suffix.push(ALNUM[(b as usize) % ALNUM.len()] as char);
        }
        let candidate = target_dir.join(format!(".usage-watch-update-{}", suffix));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Could not create unique update staging directory",
    ))
}

fn can_write_directory(dir_path: &Path) -> bool {
    if fs::create_dir_all(dir_path).is_err() {
        return false;
    }
    let probe = dir_path.join(format!(
        ".luw-write-test-{}-{}",
        std::process::id(),
        now_ms()
    ));
    if fs::write(&probe, b"").is_err() {
        return false;
    }
    let _ = fs::remove_file(&probe);
    true
}

fn verify_downloaded_binary(file_path: &Path, asset: &Json) -> Result<(), String> {
    let meta = fs::metadata(file_path).map_err(|e| format!("Failed to stat download: {}", e))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err("Downloaded update file is empty.".to_string());
    }
    let expected_size = asset.get_i64("size").unwrap_or(0);
    if expected_size > 0 && meta.len() != expected_size as u64 {
        return Err(format!(
            "Incomplete download ({} of {} bytes).",
            meta.len(),
            expected_size
        ));
    }
    match asset.get_str("kind") {
        Some("exe") => {
            let mut f = File::open(file_path)
                .map_err(|e| format!("Failed to inspect downloaded binary: {}", e))?;
            let mut magic = [0u8; 2];
            f.read_exact(&mut magic)
                .map_err(|_| "Downloaded file is not a valid Windows executable.".to_string())?;
            if magic != [0x4d, 0x5a] {
                return Err("Downloaded file is not a valid Windows executable.".to_string());
            }
        }
        Some("unix-bin") => {
            let mut f = File::open(file_path)
                .map_err(|e| format!("Failed to inspect downloaded binary: {}", e))?;
            let mut magic = [0u8; 4];
            f.read_exact(&mut magic)
                .map_err(|_| "Downloaded file is not a valid native executable.".to_string())?;
            let is_elf = magic == [0x7f, b'E', b'L', b'F'];
            let is_macho = magic == [0xcf, 0xfa, 0xed, 0xfe]
                || magic == [0xfe, 0xed, 0xfa, 0xcf]
                || magic == [0xca, 0xfe, 0xba, 0xbe]
                || magic == [0xbe, 0xba, 0xfe, 0xca];
            if !is_elf && !is_macho {
                return Err("Downloaded file is not a valid native executable.".to_string());
            }
        }
        Some("appimage") => {
            let mut f = File::open(file_path)
                .map_err(|e| format!("Failed to inspect downloaded AppImage: {}", e))?;
            let mut magic = [0u8; 4];
            f.read_exact(&mut magic)
                .map_err(|_| "Downloaded file is not a valid Linux AppImage.".to_string())?;
            if magic != [0x7f, b'E', b'L', b'F'] {
                return Err("Downloaded file is not a valid Linux AppImage.".to_string());
            }
        }
        Some("macos-app-zip") => {
            let mut f = File::open(file_path)
                .map_err(|e| format!("Failed to inspect downloaded archive: {}", e))?;
            let mut magic = [0u8; 4];
            f.read_exact(&mut magic)
                .map_err(|_| "Downloaded file is not a valid macOS app archive.".to_string())?;
            if magic != [0x50, 0x4b, 0x03, 0x04] {
                return Err("Downloaded file is not a valid macOS app archive.".to_string());
            }
        }
        _ => {}
    }
    Ok(())
}

fn remove_dir_with_retries(dir: &Path) {
    for attempt in 0..4 {
        if fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        if attempt < 3 {
            thread::sleep(Duration::from_millis(120));
        }
    }
}

fn find_enclosing_macos_app(exec_path: &Path) -> Option<PathBuf> {
    // `<dir>/UsageWatch.app/Contents/MacOS/UsageWatch`
    let macos_dir = exec_path.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    if app_dir.extension().and_then(|e| e.to_str()) == Some("app") {
        Some(app_dir.to_path_buf())
    } else {
        None
    }
}

fn detect_runtime_mode_for(
    exec_path: PathBuf,
    portable_env: Option<&Path>,
    appimage_env: Option<&Path>,
    target_os: &str,
    is_debug: bool,
) -> (String, Option<PathBuf>, PathBuf, bool) {
    if let Some(p) = portable_env.filter(|p| !p.to_string_lossy().trim().is_empty()) {
        return (
            "portable".to_string(),
            Some(PathBuf::from(p.to_string_lossy().trim())),
            exec_path,
            true,
        );
    }

    if !is_debug {
        if target_os == "macos" {
            if let Some(app_bundle) = find_enclosing_macos_app(&exec_path) {
                return ("macos-app".to_string(), Some(app_bundle), exec_path, false);
            }
        }
        if target_os == "linux" {
            if let Some(appimage) = appimage_env.filter(|p| !p.to_string_lossy().trim().is_empty())
            {
                return (
                    "appimage".to_string(),
                    Some(PathBuf::from(appimage.to_string_lossy().trim())),
                    exec_path,
                    false,
                );
            }
        }
        return (
            "portable".to_string(),
            Some(exec_path.clone()),
            exec_path,
            false,
        );
    }

    ("source".to_string(), None, exec_path, false)
}

fn detect_runtime_mode() -> (String, Option<PathBuf>, PathBuf, bool) {
    let default_name = if cfg!(windows) {
        "UsageWatch.exe"
    } else {
        "UsageWatch"
    };
    let exec_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(default_name));
    let portable_env = std::env::var("PORTABLE_EXECUTABLE_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    #[cfg(target_os = "linux")]
    let appimage_env = std::env::var("APPIMAGE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    #[cfg(not(target_os = "linux"))]
    let appimage_env: Option<PathBuf> = None;

    let target_os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };

    detect_runtime_mode_for(
        exec_path,
        portable_env.as_deref(),
        appimage_env.as_deref(),
        target_os,
        cfg!(debug_assertions),
    )
}

fn clear_appimage_mount_env(cmd: &mut Command) {
    for key in APPIMAGE_MOUNT_ENV_VARS {
        cmd.env_remove(key);
    }
}

fn unwritable_target_message(runtime_mode: &str, target_dir: &Path) -> String {
    if runtime_mode == "appimage" {
        format!(
            "Cannot write to {}. Download the latest .AppImage from GitHub Releases to update manually.",
            target_dir.display()
        )
    } else {
        format!(
            "Cannot write to {}. Update manually from the GitHub release for your platform.",
            target_dir.display()
        )
    }
}

fn spawn_update_helper(helper_exe: &Path, handoff_path: &Path, work_dir: &Path) -> Result<(), String> {
    let mut cmd = Command::new(helper_exe);
    cmd.arg("--apply-update").arg(handoff_path);
    if let Some(parent) = work_dir.parent() {
        cmd.current_dir(parent);
    }
    for (k, _) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if upper.starts_with("PORTABLE_EXECUTABLE_") || upper.starts_with("USAGE_WATCH_UPDATE") {
            cmd.env_remove(&k);
        }
    }
    clear_appimage_mount_env(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|_| {
        "Could not start the update helper. Usage Watch is still running.".to_string()
    })?;

    let ready_file = work_dir.join("ready");
    let deadline = now_ms() + 15_000;
    loop {
        if ready_file.exists() {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            if cfg!(target_os = "macos") && status.code() == Some(42) {
                return Err("macOS could not verify the update. Your installed copy is unchanged.".to_string());
            }
            return Err(
                "Could not start the update helper. Usage Watch is still running.".to_string(),
            );
        }
        if now_ms() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(
                "Could not start the update helper. Usage Watch is still running.".to_string(),
            );
        }
        thread::sleep(Duration::from_millis(75));
    }
}

struct UpdaterInner {
    state: Json,
    selected_asset: Option<Json>,
    installing: bool,
}

pub struct AppUpdater {
    owner: String,
    repo: String,
    current_version: String,
    runtime_mode: String,
    portable_exe_path: Option<PathBuf>,
    exec_path: PathBuf,
    has_wrapper_parent: bool,
    on_state_change: Arc<dyn Fn(Json) + Send + Sync>,
    inner: Arc<Mutex<UpdaterInner>>,
    cancelled: Arc<AtomicBool>,
}

impl AppUpdater {
    pub fn new(
        current_version: String,
        repo_url: String,
        on_state_change: Arc<dyn Fn(Json) + Send + Sync>,
    ) -> Self {
        let (owner, repo) = parse_repo_slug(&repo_url);
        let (runtime_mode, portable_exe_path, exec_path, has_wrapper_parent) =
            detect_runtime_mode();
        Self::new_with_runtime(
            current_version,
            owner,
            repo,
            runtime_mode,
            portable_exe_path,
            exec_path,
            has_wrapper_parent,
            on_state_change,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_runtime(
        current_version: String,
        owner: String,
        repo: String,
        runtime_mode: String,
        portable_exe_path: Option<PathBuf>,
        exec_path: PathBuf,
        has_wrapper_parent: bool,
        on_state_change: Arc<dyn Fn(Json) + Send + Sync>,
    ) -> Self {
        let release_url = format!("https://github.com/{}/{}/releases", owner, repo);
        let state = json_obj! {
            "status" => "idle",
            "currentVersion" => current_version.clone(),
            "latestVersion" => Json::Null,
            "releaseName" => "",
            "releaseNotes" => "",
            "releaseUrl" => release_url,
            "publishedAt" => Json::Null,
            "assetName" => "",
            "assetKind" => Json::Null,
            "runtimeMode" => runtime_mode.clone(),
            "sparkleLab" => cfg!(uw_sparkle_lab),
            "canAutoUpdate" => false,
            "progress" => json_obj! {
                "percent" => 0i64,
                "receivedBytes" => 0i64,
                "totalBytes" => 0i64,
            },
            "error" => "",
            "checkedAt" => Json::Null,
        };
        Self {
            owner,
            repo,
            current_version,
            runtime_mode,
            portable_exe_path,
            exec_path,
            has_wrapper_parent,
            on_state_change,
            inner: Arc::new(Mutex::new(UpdaterInner {
                state,
                selected_asset: None,
                installing: false,
            })),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn get_state(&self) -> Json {
        self.inner
            .lock()
            .map(|g| g.state.clone())
            .unwrap_or_else(|_| Json::object())
    }

    #[cfg(uw_sparkle)]
    pub(crate) fn sparkle_state(&self, status: &str, error: &str) {
        self.apply_patch(json_obj! {
            "status" => status,
            "error" => error,
            "sparkleLab" => cfg!(uw_sparkle_lab),
        });
    }

    fn apply_patch(&self, patch: Json) -> Json {
        let snapshot = {
            let Ok(mut g) = self.inner.lock() else {
                return Json::object();
            };
            if let Some(entries) = patch.as_object() {
                for (k, v) in entries {
                    g.state.set(k.clone(), v.clone());
                }
            }
            g.state.clone()
        };
        (self.on_state_change)(snapshot.clone());
        snapshot
    }

    fn resolve_install_targets(&self, asset: Option<&Json>) -> Option<(PathBuf, PathBuf)> {
        let asset = asset?;
        let kind = asset.get_str("kind")?;
        if self.runtime_mode == "portable" && (kind == "exe" || kind == "unix-bin") {
            let target = self.portable_exe_path.clone()?;
            return Some((target.clone(), target));
        }
        if self.runtime_mode == "appimage" && kind == "appimage" {
            let target = self.portable_exe_path.clone()?;
            return Some((target.clone(), target));
        }
        if self.runtime_mode == "macos-app" && kind == "macos-app-zip" {
            let app_bundle = self.portable_exe_path.clone()?;
            let launch_bin = app_bundle.join("Contents").join("MacOS").join("UsageWatch");
            return Some((app_bundle, launch_bin));
        }
        None
    }

    fn can_auto_update_asset(&self, asset: Option<&Json>) -> bool {
        #[cfg(target_os = "macos")]
        if crate::platform::unix::process::temporary_mac_copy(&self.exec_path) {
            return false;
        }
        let has_sha = asset
            .and_then(|a| a.get_str("sha256"))
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        has_sha
            && self.runtime_mode != "source"
            && self
                .resolve_install_targets(asset)
                .and_then(|(target, _)| target.parent().map(Path::to_path_buf))
                .is_some_and(|dir| can_write_directory(&dir))
    }

    fn confirm_startup_with_env(
        &self,
        version: Option<&str>,
        folder: Option<&str>,
        base_dir: Option<&Path>,
    ) -> Json {
        let (Some(ver), Some(folder_name)) = (version, folder) else {
            return self.get_state();
        };
        if ver.is_empty() || !is_valid_update_folder_name(folder_name) {
            return self.get_state();
        }
        if ver == "rollback" {
            return self.apply_patch(json_obj! {
                "status" => "error",
                "latestVersion" => self.current_version.clone(),
                "error" => "Update failed. Previous version restored.",
            });
        }
        if ver != self.current_version {
            return self.get_state();
        }

        if let Some(dir) = base_dir {
            let started_path = dir.join(folder_name).join("started");
            if let Ok(mut f) = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&started_path)
            {
                let _ = f.write_all(ver.as_bytes());
            }
        }

        let updated_state = self.apply_patch(json_obj! {
            "status" => "updated",
            "latestVersion" => ver,
        });

        let inner_clone = Arc::clone(&self.inner);
        let cb_clone = Arc::clone(&self.on_state_change);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(3500));
            let next = {
                let Ok(mut g) = inner_clone.lock() else {
                    return;
                };
                if g.state.get_str("status") != Some("updated") {
                    return;
                }
                g.state.set("status", Json::Str("up-to-date".to_string()));
                g.state.clone()
            };
            cb_clone(next);
        });

        updated_state
    }

    pub fn confirm_startup(&self) -> Json {
        let version = std::env::var("USAGE_WATCH_UPDATED_TO").ok();
        let folder = std::env::var("USAGE_WATCH_UPDATE_FOLDER").ok();
        std::env::remove_var("USAGE_WATCH_UPDATED_TO");
        std::env::remove_var("USAGE_WATCH_UPDATE_FOLDER");

        let base_dir = self
            .portable_exe_path
            .as_deref()
            .and_then(Path::parent)
            .or_else(|| self.exec_path.parent());

        self.confirm_startup_with_env(version.as_deref(), folder.as_deref(), base_dir)
    }

    pub fn check_for_updates(&self) -> Json {
        {
            let Ok(mut g) = self.inner.lock() else {
                return Json::object();
            };
            let st = g.state.get_str("status").unwrap_or("idle");
            if matches!(st, "checking" | "downloading" | "verifying" | "applying") {
                return g.state.clone();
            }
            g.selected_asset = None;
        }

        self.apply_patch(json_obj! {
            "status" => "checking",
            "error" => "",
            "canAutoUpdate" => false,
        });

        let url = format!(
            "https://api.github.com/repos/{}/{}/releases/latest",
            percent_encode_component(&self.owner),
            percent_encode_component(&self.repo),
        );
        let ua = format!("UsageWatch/{}", self.current_version);
        let headers = [
            ("Accept", "application/vnd.github+json"),
            ("User-Agent", ua.as_str()),
        ];

        let res = json_request("GET", &url, &headers, None, 8000, true);
        let now = now_ms();

        let parsed = if res.ok { res.json() } else { None };
        let Some(release) = parsed.filter(|j| j.get_str("tag_name").is_some()) else {
            let msg = match res.status {
                404 => "No GitHub releases published yet.".to_string(),
                403 => "GitHub API rate limit reached. Try again later.".to_string(),
                s if s > 0 => format!("Could not reach GitHub (HTTP {}).", s),
                _ => "Could not reach GitHub (HTTP network).".to_string(),
            };
            return self.apply_patch(json_obj! {
                "status" => "error",
                "error" => msg,
                "checkedAt" => now,
            });
        };

        let raw_tag = release.get_str("tag_name").unwrap_or("").trim();
        let latest_version = raw_tag
            .strip_prefix('v')
            .or_else(|| raw_tag.strip_prefix('V'))
            .unwrap_or(raw_tag)
            .to_string();

        let release_url = release
            .get_str("html_url")
            .filter(|u| u.len() >= 19 && u[..19].eq_ignore_ascii_case("https://github.com/"))
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!("https://github.com/{}/{}/releases/latest", self.owner, self.repo)
            });

        let release_name = release
            .get_str("name")
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("v{}", latest_version));
        let release_notes = summarize_release_notes(release.get_str("body").unwrap_or(""));
        let published_at = release.get("published_at").cloned().unwrap_or(Json::Null);

        let cmp = compare_semver(&latest_version, &self.current_version);
        if cmp <= 0 {
            if let Ok(mut g) = self.inner.lock() {
                g.selected_asset = None;
            }
            return self.apply_patch(json_obj! {
                "status" => "up-to-date",
                "latestVersion" => latest_version,
                "releaseName" => release_name,
                "releaseNotes" => release_notes,
                "releaseUrl" => release_url,
                "publishedAt" => published_at,
                "assetName" => "",
                "assetKind" => Json::Null,
                "canAutoUpdate" => false,
                "error" => "",
                "checkedAt" => now,
            });
        }

        let asset = select_release_asset(&release, &self.runtime_mode);
        let can_auto_update = self.can_auto_update_asset(asset.as_ref());

        let asset_name = asset
            .as_ref()
            .and_then(|a| a.get_str("name"))
            .unwrap_or("")
            .to_string();
        let asset_kind = asset
            .as_ref()
            .and_then(|a| a.get("kind"))
            .cloned()
            .unwrap_or(Json::Null);
        let asset_size = asset
            .as_ref()
            .and_then(|a| a.get_i64("size"))
            .unwrap_or(0);

        if let Ok(mut g) = self.inner.lock() {
            g.selected_asset = asset;
        }

        self.apply_patch(json_obj! {
            "status" => "available",
            "latestVersion" => latest_version,
            "releaseName" => release_name,
            "releaseNotes" => release_notes,
            "releaseUrl" => release_url,
            "publishedAt" => published_at,
            "assetName" => asset_name,
            "assetKind" => asset_kind,
            "canAutoUpdate" => can_auto_update,
            "progress" => json_obj! {
                "percent" => 0i64,
                "receivedBytes" => 0i64,
                "totalBytes" => asset_size,
            },
            "error" => "",
            "checkedAt" => now,
        })
    }

    pub fn cancel_download(&self) -> Json {
        let (is_downloading, total_bytes) = {
            let Ok(g) = self.inner.lock() else {
                return Json::object();
            };
            let downloading = g.state.get_str("status") == Some("downloading");
            let total = g
                .selected_asset
                .as_ref()
                .and_then(|a| a.get_i64("size"))
                .unwrap_or(0);
            (downloading, total)
        };
        if !is_downloading {
            return self.get_state();
        }
        self.cancelled.store(true, Ordering::Release);
        self.apply_patch(json_obj! {
            "status" => "available",
            "progress" => json_obj! {
                "percent" => 0i64,
                "receivedBytes" => 0i64,
                "totalBytes" => total_bytes,
            },
            "error" => "",
        })
    }

    pub fn download_and_apply(&self, quit_fn: Arc<dyn Fn() + Send + Sync>) -> Json {
        {
            let Ok(mut g) = self.inner.lock() else {
                return Json::object();
            };
            let st = g.state.get_str("status").unwrap_or("idle");
            if g.installing || matches!(st, "downloading" | "verifying" | "applying") {
                return g.state.clone();
            }
            g.installing = true;
        }

        let res = self.install_update_inner(quit_fn);

        if let Ok(mut g) = self.inner.lock() {
            g.installing = false;
        }
        res
    }

    fn install_update_inner(&self, quit_fn: Arc<dyn Fn() + Send + Sync>) -> Json {
        let needs_check = {
            let Ok(g) = self.inner.lock() else {
                return Json::object();
            };
            g.selected_asset.is_none() || g.state.get_str("status") != Some("available")
        };
        if needs_check {
            self.check_for_updates();
            if self.get_state().get_str("status") != Some("available") {
                return self.get_state();
            }
        }

        let (asset_opt, can_auto_update, latest_version) = {
            let Ok(g) = self.inner.lock() else {
                return Json::object();
            };
            (
                g.selected_asset.clone(),
                g.state.get_bool("canAutoUpdate").unwrap_or(false),
                g.state.get_str("latestVersion").unwrap_or("").to_string(),
            )
        };

        let targets = self.resolve_install_targets(asset_opt.as_ref());
        let (Some(asset), Some((target_path, launch_path))) = (asset_opt, targets) else {
            let err_msg = if self.runtime_mode == "source" {
                "In-app updates require a packaged build of Usage Watch."
            } else {
                "No compatible update asset found in this GitHub release."
            };
            return self.apply_patch(json_obj! {
                "status" => "error",
                "error" => err_msg,
            });
        };

        let target_dir = target_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        if !can_write_directory(&target_dir) {
            return self.apply_patch(json_obj! {
                "status" => "error",
                "canAutoUpdate" => false,
                "error" => unwritable_target_message(&self.runtime_mode, &target_dir),
            });
        }

        if !can_auto_update {
            let err_msg = if self.runtime_mode == "source" {
                "In-app updates require a packaged build of Usage Watch."
            } else {
                "No compatible update asset found in this GitHub release."
            };
            return self.apply_patch(json_obj! {
                "status" => "error",
                "error" => err_msg,
            });
        }

        self.cancelled.store(false, Ordering::Release);
        let asset_size = asset.get_i64("size").unwrap_or(0);
        let asset_url = asset.get_str("url").unwrap_or("").to_string();
        let expected_sha = asset.get_str("sha256").unwrap_or("").to_string();

        let mut work_dir_opt: Option<PathBuf> = None;

        let step_res: Result<(), String> = (|| {
            let work_dir = create_update_work_dir(&target_dir)
                .map_err(|e| format!("Failed to create staging directory: {}", e))?;
            work_dir_opt = Some(work_dir.clone());

            let part_path = work_dir.join("download.part");
            let helper_exe = work_dir.join(if cfg!(windows) {
                "updater.exe"
            } else {
                "updater"
            });
            let handoff_path = work_dir.join("handoff.json");

            self.apply_patch(json_obj! {
                "status" => "downloading",
                "error" => "",
                "progress" => json_obj! {
                    "percent" => 0i64,
                    "receivedBytes" => 0i64,
                    "totalBytes" => asset_size,
                },
            });

            let ua = format!("UsageWatch/{}", self.current_version);
            let headers = [
                ("User-Agent", ua.as_str()),
                ("Accept", "application/octet-stream"),
            ];

            let mut last_emit = 0i64;
            let expected_u64 = asset_size.max(0) as u64;
            let dl = download_to_file(
                &asset_url,
                &part_path,
                &headers,
                30_000,
                MAX_REDIRECTS,
                is_allowed_download_url,
                &self.cancelled,
                |received, reported_total| {
                    if self.cancelled.load(Ordering::Acquire) {
                        return;
                    }
                    let total = if reported_total > 0 {
                        reported_total
                    } else {
                        expected_u64
                    };
                    let now = now_ms();
                    if (now - last_emit) >= 100 || (total > 0 && received >= total) {
                        last_emit = now;
                        let percent = if total > 0 {
                            (((received as f64 / total as f64) * 100.0).round() as i64)
                                .clamp(0, 100)
                        } else {
                            0
                        };
                        self.apply_patch(json_obj! {
                            "status" => "downloading",
                            "progress" => json_obj! {
                                "percent" => percent,
                                "receivedBytes" => received as i64,
                                "totalBytes" => total as i64,
                            },
                        });
                    }
                },
            )?;

            if self.cancelled.load(Ordering::Acquire) {
                return Err("Download cancelled.".to_string());
            }

            self.apply_patch(json_obj! {
                "status" => "verifying",
                "progress" => json_obj! {
                    "percent" => 100i64,
                    "receivedBytes" => dl.bytes as i64,
                    "totalBytes" => dl.bytes as i64,
                },
            });

            verify_downloaded_binary(&part_path, &asset)?;
            if expected_sha.is_empty() || !dl.sha256.eq_ignore_ascii_case(&expected_sha) {
                return Err("Update checksum mismatch. Please retry.".to_string());
            }
            if let Some(disk_sha) = sha256_file_hex(&part_path) {
                if !disk_sha.eq_ignore_ascii_case(&expected_sha) {
                    return Err("Update checksum mismatch. Please retry.".to_string());
                }
            }

            // Copy our own executable into staging as the update helper
            fs::copy(&self.exec_path, &helper_exe).map_err(|_| {
                "Could not start the update helper. Usage Watch is still running.".to_string()
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&helper_exe, fs::Permissions::from_mode(0o755));
            }

            let wrapper_pid = if self.has_wrapper_parent {
                get_parent_pid()
            } else {
                0
            };
            let asset_kind_str = asset.get_str("kind").unwrap_or("exe").to_string();
            let handoff = json_obj! {
                "pid" => std::process::id() as i64,
                "wrapperPid" => wrapper_pid as i64,
                "targetPath" => target_path.to_string_lossy().into_owned(),
                "launchPath" => launch_path.to_string_lossy().into_owned(),
                "assetKind" => asset_kind_str,
                "expectedHash" => expected_sha.to_ascii_lowercase(),
                "version" => latest_version,
                "workDir" => work_dir.to_string_lossy().into_owned(),
            };
            fs::write(&handoff_path, handoff.to_string_compact().as_bytes())
                .map_err(|e| format!("Failed to write update handoff: {}", e))?;

            spawn_update_helper(&helper_exe, &handoff_path, &work_dir)?;
            Ok(())
        })();

        match step_res {
            Ok(()) => {
                let applying_state = self.apply_patch(json_obj! {
                    "status" => "applying",
                    "error" => "",
                });
                (quit_fn)();
                applying_state
            }
            Err(msg) => {
                if let Some(wd) = work_dir_opt {
                    remove_dir_with_retries(&wd);
                }
                if self.cancelled.load(Ordering::Acquire) {
                    self.apply_patch(json_obj! {
                        "status" => "available",
                        "error" => "",
                        "progress" => json_obj! {
                            "percent" => 0i64,
                            "receivedBytes" => 0i64,
                            "totalBytes" => asset_size,
                        },
                    })
                } else {
                    self.apply_patch(json_obj! {
                        "status" => "error",
                        "error" => msg,
                    })
                }
            }
        }
    }
}

fn copy_file_exclusive(src: &Path, dst: &Path) -> io::Result<()> {
    let mut reader = File::open(src)?;
    let mut writer = OpenOptions::new().write(true).create_new(true).open(dst)?;
    io::copy(&mut reader, &mut writer)?;
    writer.flush()?;
    Ok(())
}

fn is_retryable_replace_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33) | Some(16))
}

fn replace_file_with_retry(source: &Path, target: &Path) -> io::Result<()> {
    for attempt in 0..=60 {
        match fs::rename(source, target) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if !is_retryable_replace_error(&e) || attempt >= 60 {
                    return Err(e);
                }
                thread::sleep(Duration::from_millis(250));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Other,
        "Exceeded retries replacing executable",
    ))
}

fn launch_and_monitor(
    launch_path: &Path,
    result_version: &str,
    work_dir: &Path,
    started_path: &Path,
) -> Result<(), String> {
    let folder_name = work_dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut cmd = Command::new(launch_path);
    if let Some(cwd) = launch_path.parent() {
        cmd.current_dir(cwd);
    }
    cmd.env("USAGE_WATCH_UPDATED_TO", result_version)
        .env("USAGE_WATCH_UPDATE_FOLDER", &folder_name)
        .env_remove("ELECTRON_RUN_AS_NODE");
    clear_appimage_mount_env(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to launch updated binary: {}", e))?;

    if result_version == "rollback" {
        return Ok(());
    }

    // Monitor up to 20s (100 * 200ms) for `started` acknowledgement or premature crash
    for _ in 0..100 {
        if fs::read_to_string(started_path).is_ok_and(|v| v == result_version) {
            return Ok(());
        }
        if let Ok(Some(_)) = child.try_wait() {
            return Err("Startup failed".to_string());
        }
        thread::sleep(Duration::from_millis(200));
    }
    // A running process alone does not confirm the requested Mac version.
    if cfg!(target_os = "macos") {
        let _ = child.kill();
        let _ = child.wait();
        return Err("Updated app did not confirm startup".to_string());
    }
    Ok(())
}

fn schedule_self_cleanup(helper_exe: Option<&Path>, work_dir: &Path) {
    if fs::remove_dir(work_dir).is_ok() {
        return;
    }
    #[cfg(windows)]
    {
        if let Some(exe) = helper_exe {
            if exe.starts_with(work_dir) {
                let exe_s = exe.to_string_lossy().replace('"', "\"\"");
                let dir_s = work_dir.to_string_lossy().replace('"', "\"\"");
                let script = format!(
                    "ping -n 2 127.0.0.1 >nul & del /f /q \"{}\" >nul 2>&1 & rmdir \"{}\" >nul 2>&1",
                    exe_s, dir_s
                );
                // DETACHED_PROCESS would override CREATE_NO_WINDOW and let ping open a console.
                let mut cmd = Command::new("cmd.exe");
                cmd.raw_arg(format!("/d /s /c \"{}\"", script))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW);
                let _ = cmd.spawn();
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = helper_exe;
        let dir_s = work_dir.to_string_lossy().replace('\'', "'\\''");
        let script = format!("sleep 1; rm -rf '{}'", dir_s);
        let _ = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// Self-contained native atomic swap helper (invoked as `updater --apply-update <handoff.json>`).
pub fn run_apply_update_helper(handoff_path: &str) -> i32 {
    let raw = if handoff_path.trim_start().starts_with('{') {
        handoff_path.to_string()
    } else {
        match fs::read_to_string(handoff_path) {
            Ok(s) => s,
            Err(_) => return 1,
        }
    };

    let Ok(handoff) = Json::parse(&raw) else {
        return 1;
    };

    let pid = handoff
        .get_i64("pid")
        .filter(|&p| p > 0)
        .map(|p| p as u32)
        .unwrap_or(0);
    let wrapper_pid = handoff
        .get_i64("wrapperPid")
        .filter(|&p| p > 0)
        .map(|p| p as u32)
        .unwrap_or(0);
    let Some(target_path_str) = handoff.get_str("targetPath").filter(|s| !s.is_empty()) else {
        return 1;
    };
    let Some(launch_path_str) = handoff.get_str("launchPath").filter(|s| !s.is_empty()) else {
        return 1;
    };
    let Some(expected_hash) = handoff.get_str("expectedHash").filter(|s| !s.is_empty()) else {
        return 1;
    };
    let Some(version) = handoff.get_str("version").filter(|s| !s.is_empty()) else {
        return 1;
    };
    let asset_kind = handoff.get_str("assetKind").unwrap_or("exe");

    let target_path = PathBuf::from(target_path_str);
    let launch_path = PathBuf::from(launch_path_str);
    let work_dir = handoff
        .get_str("workDir")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| Path::new(handoff_path).parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    let folder_ok = work_dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(is_valid_update_folder_name)
        .unwrap_or(false);
    if !folder_ok {
        return 1;
    }

    let staged = work_dir.join("download.part");
    let backup = work_dir.join("previous.bin");
    let backup_app = work_dir.join("previous.app");
    let extract_dir = work_dir.join("extracted");
    let ready = work_dir.join("ready");
    let started = work_dir.join("started");
    let handoff_file = work_dir.join("handoff.json");

    // 1. Re-verify SHA-256 and live parent PID
    let Some(actual_hash) = sha256_file_hex(&staged) else {
        return 1;
    };
    if !actual_hash.eq_ignore_ascii_case(expected_hash) || !is_pid_alive(pid) {
        return 1;
    }

    // 2. Prepare backup / extract staged macOS .app before signalling ready
    let is_macos_app = asset_kind == "macos-app-zip";
    let mut extracted_app_path: Option<PathBuf> = None;
    if is_macos_app {
        if fs::create_dir_all(&extract_dir).is_err() {
            return 1;
        }
        let ok = Command::new("/usr/bin/ditto")
            .arg("-xk")
            .arg(&staged)
            .arg(&extract_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return 1;
        }
        // Keep the installed copy running if macOS would reject the replacement.
        let app_p = extract_dir.join("UsageWatch.app");
        if !app_p.is_dir()
            || app_p.is_symlink()
            || !app_p.join("Contents/MacOS/UsageWatch").is_file()
            || !Command::new("/usr/libexec/PlistBuddy")
                .args(["-c", "Print :CFBundleShortVersionString"])
                .arg(app_p.join("Contents/Info.plist"))
                .output()
                .is_ok_and(|out| out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == version)
            || !Command::new("/usr/sbin/spctl")
                .args(["--assess", "--type", "execute"])
                .arg(&app_p)
                .status()
                .is_ok_and(|status| status.success())
        {
            return 42;
        }
        extracted_app_path = Some(app_p);
    } else {
        if copy_file_exclusive(&target_path, &backup).is_err() {
            return 1;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&backup, fs::Permissions::from_mode(0o755));
            let _ = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755));
        }
    }

    // 3. Signal ready
    let wrote_ready = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ready)
        .and_then(|mut f| f.write_all(b"ready"));
    if wrote_ready.is_err() {
        let _ = fs::remove_file(&backup);
        return 1;
    }

    // 4. Wait for main PID (up to 30s) and wrapper PID (up to 10s) to exit
    for _ in 0..300 {
        if !is_pid_alive(pid) {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    if is_pid_alive(pid) {
        return 0;
    }
    if wrapper_pid > 0 {
        for _ in 0..100 {
            if !is_pid_alive(wrapper_pid) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    // 5. Atomic swap + 20s startup monitor + automatic rollback
    let mut swapped = false;
    let outcome: Result<(), String> = if is_macos_app {
        (|| {
            let new_app = extracted_app_path
                .as_ref()
                .ok_or_else(|| "Missing extracted app".to_string())?;
            replace_file_with_retry(&target_path, &backup_app)
                .map_err(|e| format!("Backup app failed: {}", e))?;
            if let Err(e) = replace_file_with_retry(new_app, &target_path) {
                return Err(format!("Swap app failed: {}", e));
            }
            swapped = true;
            launch_and_monitor(&launch_path, version, &work_dir, &started)?;
            Ok(())
        })()
    } else {
        (|| {
            replace_file_with_retry(&staged, &target_path)
                .map_err(|e| format!("Swap failed: {}", e))?;
            swapped = true;
            launch_and_monitor(&launch_path, version, &work_dir, &started)?;
            Ok(())
        })()
    };

    if outcome.is_err() {
        if is_macos_app && backup_app.exists() {
            // Preserve the backup if either move fails. Never clean up the
            // only remaining copy of the user's previous installation.
            if swapped && replace_file_with_retry(&target_path, &work_dir.join("failed.app")).is_err() {
                return 1;
            }
            if replace_file_with_retry(&backup_app, &target_path).is_err() {
                return 1;
            }
        } else if swapped && !is_macos_app {
            let _ = replace_file_with_retry(&backup, &target_path);
        }
        if launch_and_monitor(&launch_path, "rollback", &work_dir, &started).is_err() {
            return 1;
        }
    }

    // 6. Clean up staging files and schedule removal of updater + work_dir
    for f in [&ready, &started, &backup, &staged, &handoff_file] {
        let _ = fs::remove_file(f);
    }
    let _ = fs::remove_dir_all(&extract_dir);
    let _ = fs::remove_dir_all(&backup_app);
    let self_exe = std::env::current_exe().ok();
    schedule_self_cleanup(self_exe.as_deref(), &work_dir);

    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_cleanup_removes_helper_after_exit() {
        let dir = std::env::temp_dir().join(format!("uw cleanup {}", now_ms()));
        fs::create_dir(&dir).unwrap();
        let helper = dir.join("update helper.exe");
        fs::write(&helper, b"placeholder").unwrap();
        schedule_self_cleanup(Some(&helper), &dir);
        for _ in 0..100 {
            if !dir.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("Update helper directory still exists");
    }

    #[test]
    fn parses_repo_slugs_and_compares_semver() {
        assert_eq!(
            parse_repo_slug("https://github.com/Bil8l/usage-watch.git"),
            ("Bil8l".to_string(), "usage-watch".to_string())
        );
        assert_eq!(
            parse_repo_slug("git@github.com:Bil8l/usage-watch.git"),
            ("Bil8l".to_string(), "usage-watch".to_string())
        );
        assert_eq!(
            parse_repo_slug("Bil8l/usage-watch"),
            ("Bil8l".to_string(), "usage-watch".to_string())
        );
        assert_eq!(
            parse_repo_slug("not-a-repo"),
            ("Bil8l".to_string(), "usage-watch".to_string())
        );

        assert_eq!(compare_semver("1.1.0", "1.0.0"), 1);
        assert_eq!(compare_semver("v1.0.10", "v1.0.2"), 1);
        assert_eq!(compare_semver("1.0.0", "1.0.0"), 0);
        assert_eq!(compare_semver("1.0.0-beta.1", "1.0.0"), -1);
        assert_eq!(compare_semver("1.0.0", "1.0.0-beta.1"), 1);
        assert_eq!(compare_semver("1.0.0-beta.2", "1.0.0-beta.10"), -1);
        assert_eq!(compare_semver("invalid", "1.0.0"), 0);
    }

    #[test]
    fn enforces_https_download_allowlist_and_sha256_digest() {
        assert!(is_allowed_download_url(
            "https://github.com/Bil8l/usage-watch/releases/download/v1.1.0/UsageWatch.exe"
        ));
        assert!(is_allowed_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123"
        ));
        assert!(is_allowed_download_url(
            "https://custom.githubusercontent.com/asset.exe"
        ));
        assert!(!is_allowed_download_url(
            "http://github.com/Bil8l/usage-watch/releases/download/v1.1.0/UsageWatch.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://evil.example.com/UsageWatch.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://user:pass@github.com/UsageWatch.exe"
        ));

        let sha = "330a10a5ddc98d754abfb64dc1ed03c5f98a4d0686b7e7aced639c84019a901e";
        assert_eq!(
            extract_sha256_digest(&format!("sha256:{}", sha.to_ascii_uppercase())),
            Some(sha.to_string())
        );
        assert_eq!(extract_sha256_digest("sha256:not-a-hash"), None);
        assert_eq!(extract_sha256_digest("md5:1234"), None);
    }

    #[test]
    fn selects_optimal_release_asset_and_summarizes_notes() {
        let sha = "330a10a5ddc98d754abfb64dc1ed03c5f98a4d0686b7e7aced639c84019a901e";
        let release = json_obj! {
            "tag_name" => "v1.2.0",
            "assets" => vec![
                json_obj! {
                    "name" => "UsageWatch.exe",
                    "size" => 84_000_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.2.0/UsageWatch.exe",
                },
                json_obj! {
                    "name" => "app.asar",
                    "size" => 102_400i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.2.0/app.asar",
                },
            ],
        };

        let portable =
            select_release_asset_for_platform(&release, "portable", "windows", "x86_64").unwrap();
        assert_eq!(portable.get_str("name"), Some("UsageWatch.exe"));
        assert_eq!(portable.get_str("kind"), Some("exe"));
        assert_eq!(portable.get_str("sha256"), Some(sha));

        let unpacked =
            select_release_asset_for_platform(&release, "unpacked", "windows", "x86_64").unwrap();
        assert_eq!(unpacked.get_str("name"), Some("app.asar"));
        assert_eq!(unpacked.get_str("kind"), Some("asar"));

        // Verify cross-platform macOS and Linux asset selection
        let multi_release = json_obj! {
            "tag_name" => "v1.5.0",
            "assets" => vec![
                json_obj! {
                    "name" => "UsageWatch.exe",
                    "size" => 1_300_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.5.0/UsageWatch.exe",
                },
                json_obj! {
                    "name" => "UsageWatch-macOS-app.zip",
                    "size" => 1_800_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.5.0/UsageWatch-macOS-app.zip",
                },
                json_obj! {
                    "name" => "UsageWatch-linux-x86_64",
                    "size" => 1_400_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.5.0/UsageWatch-linux-x86_64",
                },
                json_obj! {
                    "name" => "UsageWatch-linux-aarch64",
                    "size" => 1_400_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.5.0/UsageWatch-linux-aarch64",
                },
            ],
        };
        let mac_app =
            select_release_asset_for_platform(&multi_release, "macos-app", "macos", "aarch64")
                .unwrap();
        assert_eq!(mac_app.get_str("name"), Some("UsageWatch-macOS-app.zip"));
        assert_eq!(mac_app.get_str("kind"), Some("macos-app-zip"));

        // A similarly named ZIP must not displace the supported installer.
        let unrelated_zip = json_obj! {
            "name" => "UsageWatch-macOS-symbols.zip",
            "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.6.0/UsageWatch-macOS-symbols.zip",
        };
        let manual_release = json_obj! {
            "assets" => vec![unrelated_zip, json_obj! {
                "name" => "UsageWatch-macOS.dmg",
                "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.5.7/UsageWatch-macOS.dmg",
                "digest" => format!("sha256:{}", sha),
            }],
        };
        for arch in ["aarch64", "x86_64"] {
            let installer = select_release_asset_for_platform(
                &manual_release, "macos-app", "macos", arch,
            ).unwrap();
            assert_eq!(installer.get_str("kind"), Some("dmg"));
        }

        let linux_x64 =
            select_release_asset_for_platform(&multi_release, "portable", "linux", "x86_64")
                .unwrap();
        assert_eq!(linux_x64.get_str("name"), Some("UsageWatch-linux-x86_64"));
        assert_eq!(linux_x64.get_str("kind"), Some("unix-bin"));

        let linux_arm =
            select_release_asset_for_platform(&multi_release, "portable", "linux", "aarch64")
                .unwrap();
        assert_eq!(linux_arm.get_str("name"), Some("UsageWatch-linux-aarch64"));
        assert_eq!(linux_arm.get_str("kind"), Some("unix-bin"));

        for suffix in ["rpm", "pkg.tar.zst"] {
            let package_only = json_obj! {
                "assets" => vec![json_obj! {
                    "name" => format!("UsageWatch-linux-x86_64.{}", suffix),
                    "size" => 700_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => format!("https://github.com/Bil8l/usage-watch/releases/download/v1.5.0/UsageWatch-linux-x86_64.{}", suffix),
                }],
            };
            assert!(select_release_asset_for_platform(
                &package_only, "portable", "linux", "x86_64"
            ).is_none());
        }

        let notes = summarize_release_notes("<!-- comment -->\r\n- Fix A\r\n\r\n- Fix B\r\n");
        assert_eq!(notes, "- Fix A\n- Fix B");
    }

    #[test]
    fn confirm_startup_acknowledges_only_expected_version_and_handles_rollback() {
        let dir = std::env::temp_dir().join(format!("uw_updater_test_{}", now_ms()));
        let folder_name = ".usage-watch-update-Ab12Cd";
        let update_dir = dir.join(folder_name);
        fs::create_dir_all(&update_dir).unwrap();

        let exe = dir.join("UsageWatch.exe");
        let updater = AppUpdater::new_with_runtime(
            "1.5.0".to_string(),
            "Bil8l".to_string(),
            "usage-watch".to_string(),
            "portable".to_string(),
            Some(exe.clone()),
            exe,
            false,
            Arc::new(|_| {}),
        );

        let started_path = update_dir.join("started");

        // Wrong version does NOT write `started`
        updater.confirm_startup_with_env(Some("2.0.0"), Some(folder_name), Some(&dir));
        assert!(!started_path.exists());

        // Invalid folder name is rejected
        updater.confirm_startup_with_env(Some("1.5.0"), Some("../escape"), Some(&dir));
        assert!(!started_path.exists());

        // Matching version writes `started` and enters `updated` state
        let st = updater.confirm_startup_with_env(Some("1.5.0"), Some(folder_name), Some(&dir));
        assert_eq!(st.get_str("status"), Some("updated"));
        assert_eq!(fs::read_to_string(&started_path).unwrap(), "1.5.0");

        // Rollback sets error state
        let rb = updater.confirm_startup_with_env(Some("rollback"), Some(folder_name), Some(&dir));
        assert_eq!(rb.get_str("status"), Some("error"));
        assert!(rb.get_str("error").unwrap_or("").contains("restored"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verifies_downloaded_binary_magic_and_size() {
        let dir = std::env::temp_dir().join(format!("uw_verify_test_{}", now_ms()));
        fs::create_dir_all(&dir).unwrap();

        let good_exe = dir.join("good.part");
        fs::write(&good_exe, b"MZhello").unwrap();
        let good_asset = json_obj! { "kind" => "exe", "size" => 7i64 };
        assert!(verify_downloaded_binary(&good_exe, &good_asset).is_ok());

        let bad_magic = dir.join("bad.part");
        fs::write(&bad_magic, b"NOhello").unwrap();
        assert!(verify_downloaded_binary(&bad_magic, &good_asset).is_err());

        let bad_size = json_obj! { "kind" => "exe", "size" => 999i64 };
        assert!(verify_downloaded_binary(&good_exe, &bad_size).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn selects_appimage_assets_and_isolates_from_standalone_linux() {
        let sha = "330a10a5ddc98d754abfb64dc1ed03c5f98a4d0686b7e7aced639c84019a901e";
        let release = json_obj! {
            "tag_name" => "v1.6.0",
            "assets" => vec![
                json_obj! {
                    "name" => "UsageWatch-linux-x86_64",
                    "size" => 1_400_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.6.0/UsageWatch-linux-x86_64",
                },
                json_obj! {
                    "name" => "UsageWatch-linux-aarch64",
                    "size" => 1_400_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.6.0/UsageWatch-linux-aarch64",
                },
                json_obj! {
                    "name" => "UsageWatch-linux-x86_64.AppImage",
                    "size" => 1_900_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.6.0/UsageWatch-linux-x86_64.AppImage",
                },
                json_obj! {
                    "name" => "UsageWatch-linux-aarch64.AppImage",
                    "size" => 1_900_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.6.0/UsageWatch-linux-aarch64.AppImage",
                },
                json_obj! {
                    "name" => "UsageWatch-linux-x86_64.deb",
                    "size" => 900_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.6.0/UsageWatch-linux-x86_64.deb",
                },
            ],
        };

        let appimage_x64 =
            select_release_asset_for_platform(&release, "appimage", "linux", "x86_64").unwrap();
        assert_eq!(
            appimage_x64.get_str("name"),
            Some("UsageWatch-linux-x86_64.AppImage")
        );
        assert_eq!(appimage_x64.get_str("kind"), Some("appimage"));
        assert_eq!(appimage_x64.get_str("sha256"), Some(sha));

        let appimage_arm =
            select_release_asset_for_platform(&release, "appimage", "linux", "aarch64").unwrap();
        assert_eq!(
            appimage_arm.get_str("name"),
            Some("UsageWatch-linux-aarch64.AppImage")
        );
        assert_eq!(appimage_arm.get_str("kind"), Some("appimage"));

        // Non-AppImage portable Linux still picks standalone binary over AppImage
        let portable_x64 =
            select_release_asset_for_platform(&release, "portable", "linux", "x86_64").unwrap();
        assert_eq!(
            portable_x64.get_str("name"),
            Some("UsageWatch-linux-x86_64")
        );
        assert_eq!(portable_x64.get_str("kind"), Some("unix-bin"));

        // AppImage mode never falls back to raw standalone binary or packages
        let no_appimage_release = json_obj! {
            "assets" => vec![
                json_obj! {
                    "name" => "UsageWatch-linux-x86_64",
                    "size" => 1_400_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.5.0/UsageWatch-linux-x86_64",
                },
                json_obj! {
                    "name" => "UsageWatch-linux-x86_64.deb",
                    "size" => 900_000i64,
                    "digest" => format!("sha256:{}", sha),
                    "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.5.0/UsageWatch-linux-x86_64.deb",
                },
            ],
        };
        assert!(select_release_asset_for_platform(
            &no_appimage_release,
            "appimage",
            "linux",
            "x86_64"
        )
        .is_none());

        // Portable Linux fallback excludes .AppImage so it never treats an AppImage as a raw binary
        let appimage_only_release = json_obj! {
            "assets" => vec![json_obj! {
                "name" => "UsageWatch-linux-x86_64.AppImage",
                "size" => 1_900_000i64,
                "digest" => format!("sha256:{}", sha),
                "browser_download_url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.6.0/UsageWatch-linux-x86_64.AppImage",
            }],
        };
        assert!(select_release_asset_for_platform(
            &appimage_only_release,
            "portable",
            "linux",
            "x86_64"
        )
        .is_none());
    }

    #[test]
    fn detects_appimage_runtime_mode_and_resolves_appimage_targets() {
        let mount_exe = PathBuf::from("/tmp/.mount_UsageWabc123/usr/bin/UsageWatch");
        let appimage_path = PathBuf::from("/home/user/Applications/UsageWatch-linux-x86_64.AppImage");

        let (mode, target, exec, has_wrapper) = detect_runtime_mode_for(
            mount_exe.clone(),
            None,
            Some(&appimage_path),
            "linux",
            false,
        );
        assert_eq!(mode, "appimage");
        assert_eq!(target, Some(appimage_path.clone()));
        assert_eq!(exec, mount_exe);
        assert!(!has_wrapper);

        // Blank APPIMAGE falls back to portable
        let (mode_blank, target_blank, _, _) = detect_runtime_mode_for(
            mount_exe.clone(),
            None,
            Some(Path::new("   ")),
            "linux",
            false,
        );
        assert_eq!(mode_blank, "portable");
        assert_eq!(target_blank, Some(mount_exe.clone()));

        // Non-Linux ignores APPIMAGE
        let (mode_win, target_win, _, _) = detect_runtime_mode_for(
            PathBuf::from("C:\\Tools\\UsageWatch.exe"),
            None,
            Some(&appimage_path),
            "windows",
            false,
        );
        assert_eq!(mode_win, "portable");
        assert_eq!(target_win, Some(PathBuf::from("C:\\Tools\\UsageWatch.exe")));

        // Debug builds remain source mode even if APPIMAGE is present in parent env
        let (mode_dbg, target_dbg, _, _) = detect_runtime_mode_for(
            mount_exe.clone(),
            None,
            Some(&appimage_path),
            "linux",
            true,
        );
        assert_eq!(mode_dbg, "source");
        assert_eq!(target_dbg, None);

        // Target resolution uses $APPIMAGE, NOT the FUSE mount exec_path
        let updater = AppUpdater::new_with_runtime(
            "1.5.0".to_string(),
            "Bil8l".to_string(),
            "usage-watch".to_string(),
            "appimage".to_string(),
            Some(appimage_path.clone()),
            mount_exe,
            false,
            Arc::new(|_| {}),
        );
        let appimage_asset = json_obj! { "kind" => "appimage" };
        let unix_bin_asset = json_obj! { "kind" => "unix-bin" };
        assert_eq!(
            updater.resolve_install_targets(Some(&appimage_asset)),
            Some((appimage_path.clone(), appimage_path))
        );
        assert_eq!(updater.resolve_install_targets(Some(&unix_bin_asset)), None);
    }

    #[test]
    fn appimage_writability_and_manual_update_guidance() {
        let sha = "330a10a5ddc98d754abfb64dc1ed03c5f98a4d0686b7e7aced639c84019a901e";
        let dir = std::env::temp_dir().join(format!("uw_appimage_write_{}", now_ms()));
        let apps_dir = dir.join("Applications");
        fs::create_dir_all(&apps_dir).unwrap();

        // File blocking directory creation simulates an unwritable parent cross-platform
        let unwritable_blocker = dir.join("readonly_blocker");
        fs::write(&unwritable_blocker, b"not-a-dir").unwrap();
        let fake_fuse_exe = unwritable_blocker.join("usr").join("bin").join("UsageWatch");

        let appimage_asset = json_obj! {
            "name" => "UsageWatch-linux-x86_64.AppImage",
            "kind" => "appimage",
            "size" => 1_900_000i64,
            "sha256" => sha,
            "url" => "https://github.com/Bil8l/usage-watch/releases/download/v1.6.0/UsageWatch-linux-x86_64.AppImage",
        };

        // Writable $APPIMAGE directory allows auto-update even though FUSE exec_path is unwritable
        let writable_appimage = apps_dir.join("UsageWatch-linux-x86_64.AppImage");
        let writable_updater = AppUpdater::new_with_runtime(
            "1.5.0".to_string(),
            "Bil8l".to_string(),
            "usage-watch".to_string(),
            "appimage".to_string(),
            Some(writable_appimage.clone()),
            fake_fuse_exe.clone(),
            false,
            Arc::new(|_| {}),
        );
        assert!(writable_updater.can_auto_update_asset(Some(&appimage_asset)));

        // confirm_startup uses $APPIMAGE parent dir rather than FUSE mount dir
        let folder_name = ".usage-watch-update-Ap12Im";
        let update_dir = apps_dir.join(folder_name);
        fs::create_dir_all(&update_dir).unwrap();
        let st = writable_updater.confirm_startup_with_env(
            Some("1.5.0"),
            Some(folder_name),
            writable_appimage.parent(),
        );
        assert_eq!(st.get_str("status"), Some("updated"));
        assert!(update_dir.join("started").exists());

        // Unwritable $APPIMAGE directory disables auto-update and gives clean .AppImage manual guidance
        let unwritable_appimage = unwritable_blocker.join("UsageWatch-linux-x86_64.AppImage");
        let unwritable_updater = AppUpdater::new_with_runtime(
            "1.5.0".to_string(),
            "Bil8l".to_string(),
            "usage-watch".to_string(),
            "appimage".to_string(),
            Some(unwritable_appimage),
            fake_fuse_exe,
            false,
            Arc::new(|_| {}),
        );
        assert!(!unwritable_updater.can_auto_update_asset(Some(&appimage_asset)));

        {
            let mut g = unwritable_updater.inner.lock().unwrap();
            g.selected_asset = Some(appimage_asset);
            g.state.set("status", Json::Str("available".to_string()));
            g.state.set("latestVersion", Json::Str("1.6.0".to_string()));
            g.state.set("canAutoUpdate", Json::Bool(false));
        }
        let apply_res = unwritable_updater.download_and_apply(Arc::new(|| {}));
        assert_eq!(apply_res.get_str("status"), Some("error"));
        assert_eq!(apply_res.get_bool("canAutoUpdate"), Some(false));
        let err = apply_res.get_str("error").unwrap_or("");
        assert!(err.contains(".AppImage"), "unexpected error: {}", err);
        assert!(!err.contains("UsageWatch.exe"), "unexpected error: {}", err);
        assert!(!err.contains("dpkg"), "unexpected error: {}", err);
        assert!(!err.contains("pacman"), "unexpected error: {}", err);

        // Explicit /opt message check
        let opt_msg = unwritable_target_message("appimage", Path::new("/opt"));
        assert!(opt_msg.contains("/opt"));
        assert!(opt_msg.contains(".AppImage"));
        assert!(!opt_msg.contains("UsageWatch.exe"));
        assert!(!opt_msg.contains("dpkg"));
        assert!(!opt_msg.contains("pacman"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verifies_appimage_magic_bytes() {
        let dir = std::env::temp_dir().join(format!("uw_appimage_magic_{}", now_ms()));
        fs::create_dir_all(&dir).unwrap();

        // Standard type-2 AppImage ELF header (\x7fELF + AI\x02 at offset 8)
        let type2_path = dir.join("type2.AppImage");
        let type2_bytes = b"\x7fELF\x02\x01\x01\x00AI\x02\x00\x00\x00\x00\x00";
        fs::write(&type2_path, type2_bytes).unwrap();
        let type2_asset = json_obj! { "kind" => "appimage", "size" => type2_bytes.len() as i64 };
        assert!(verify_downloaded_binary(&type2_path, &type2_asset).is_ok());

        // Plain ELF header also accepted
        let elf_path = dir.join("plain_elf.AppImage");
        let elf_bytes = b"\x7fELF\x02\x01\x01\x00";
        fs::write(&elf_path, elf_bytes).unwrap();
        let elf_asset = json_obj! { "kind" => "appimage", "size" => elf_bytes.len() as i64 };
        assert!(verify_downloaded_binary(&elf_path, &elf_asset).is_ok());

        // Reject Mach-O, Windows PE, HTML, and truncated files
        for (name, bytes) in [
            ("macho.AppImage", b"\xcf\xfa\xed\xfe\x00\x00\x00\x00".as_slice()),
            ("pe.AppImage", b"MZ\x90\x00\x03\x00\x00\x00".as_slice()),
            ("html.AppImage", b"<!DOCTYPE html>".as_slice()),
            ("short.AppImage", b"\x7fEL".as_slice()),
        ] {
            let p = dir.join(name);
            fs::write(&p, bytes).unwrap();
            let asset = json_obj! { "kind" => "appimage", "size" => bytes.len() as i64 };
            let err = verify_downloaded_binary(&p, &asset).unwrap_err();
            assert!(
                err.contains("AppImage"),
                "expected AppImage error for {}, got: {}",
                name,
                err
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
