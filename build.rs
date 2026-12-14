use std::env;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
mod win_compress {
    use super::*;
    pub const COMPRESS_ALGORITHM_LZMS: u32 = 5;

    #[link(name = "cabinet")]
    extern "system" {
        fn CreateCompressor(
            algorithm: u32,
            allocation_routines: *const c_void,
            compressor_handle: *mut *mut c_void,
        ) -> i32;
        fn Compress(
            compressor_handle: *mut c_void,
            uncompressed_data: *const u8,
            uncompressed_data_size: usize,
            compressed_buffer: *mut u8,
            compressed_buffer_size: usize,
            compressed_data_size: *mut usize,
        ) -> i32;
        fn CloseCompressor(compressor_handle: *mut c_void) -> i32;
    }

    pub fn compress_lzms(data: &[u8]) -> Option<Vec<u8>> {
        if data.is_empty() {
            return Some(Vec::new());
        }
        unsafe {
            let mut handle: *mut c_void = std::ptr::null_mut();
            if CreateCompressor(COMPRESS_ALGORITHM_LZMS, std::ptr::null(), &mut handle) == 0 {
                return None;
            }
            let mut out_size: usize = 0;
            let _ = Compress(
                handle,
                data.as_ptr(),
                data.len(),
                std::ptr::null_mut(),
                0,
                &mut out_size,
            );
            if out_size == 0 {
                CloseCompressor(handle);
                return None;
            }
            let mut buf = vec![0u8; out_size];
            let mut written: usize = 0;
            let ok = Compress(
                handle,
                data.as_ptr(),
                data.len(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut written,
            );
            CloseCompressor(handle);
            if ok == 0 {
                return None;
            }
            buf.truncate(written);
            Some(buf)
        }
    }
}

fn find_msvc_rc() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let Ok(entries) = fs::read_dir(kits_bin) else {
        return None;
    };
    let mut candidates: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("x64").join("rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}

fn collect_files(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    items.sort_by_key(|e| e.file_name());
    for entry in items {
        let p = entry.path();
        if p.is_dir() {
            collect_files(base, &p, out);
        } else if p.is_file() {
            if let Ok(rel) = p.strip_prefix(base) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                out.push((rel_str, p));
            }
        }
    }
}

fn mime_for(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".woff2") {
        "font/woff2"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".ico") {
        "image/x-icon"
    } else if lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else {
        "text/plain; charset=utf-8"
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    // Read metadata directly from Cargo.toml env vars (single source of truth)
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.4.0".to_string());
    let repo = env::var("CARGO_PKG_REPOSITORY").unwrap_or_default();
    let support_url = env::var("UW_SUPPORT_URL").unwrap_or_default();
    println!("cargo:rustc-env=UW_APP_VERSION={}", version);
    println!("cargo:rustc-env=UW_APP_REPO={}", repo);
    println!("cargo:rustc-env=UW_SUPPORT_URL={}", support_url);
    println!("cargo:rerun-if-env-changed=UW_SUPPORT_URL");

    // Pack ui/* into a single LZMS-compressed blob embedded inside the executable
    let ui_dir = manifest_dir.join("ui");
    let mut files = Vec::new();
    collect_files(&ui_dir, &ui_dir, &mut files);
    for (_, p) in &files {
        println!("cargo:rerun-if-changed={}", p.display());
    }

    // Build concatenated raw bundle and index table:
    // Compressing all renderer files together into one LZMS stream gives strong
    // cross-file dictionary compression without risking hand-rolled JS/CSS minifier bugs.
    let mut bundle_raw: Vec<u8> = Vec::new();
    let mut entries_meta: Vec<(String, &'static str, usize, usize)> = Vec::new();
    for (rel, path) in &files {
        let lower = rel.to_ascii_lowercase();
        if lower.ends_with("-license.txt") {
            continue;
        }
        let data = fs::read(path).expect("read renderer asset");
        let offset = bundle_raw.len();
        let len = data.len();
        bundle_raw.extend_from_slice(&data);
        entries_meta.push((rel.clone(), mime_for(rel), offset, len));
    }

    let raw_len = bundle_raw.len();
    #[cfg(windows)]
    let (compressed_bytes, is_lzms) = match win_compress::compress_lzms(&bundle_raw) {
        Some(c) if c.len() < bundle_raw.len() => (c, true),
        _ => (bundle_raw.clone(), false),
    };
    #[cfg(not(windows))]
    let (compressed_bytes, is_lzms) = (bundle_raw.clone(), false);

    let blob_path = out_dir.join("renderer_bundle.bin");
    fs::write(&blob_path, &compressed_bytes).expect("write renderer bundle");

    let mut code = String::new();
    code.push_str(&format!("pub const BUNDLE_IS_LZMS: bool = {};\n", is_lzms));
    code.push_str(&format!("pub const BUNDLE_RAW_LEN: usize = {};\n", raw_len));
    code.push_str("pub const BUNDLE_DATA: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/renderer_bundle.bin\"));\n");
    code.push_str("pub const ASSET_ENTRIES: &[(&str, &str, usize, usize)] = &[\n");
    for (rel, mime, offset, len) in &entries_meta {
        code.push_str(&format!(
            "    ({:?}, {:?}, {}, {}),\n",
            rel, mime, offset, len
        ));
    }
    code.push_str("];\n");
    fs::write(out_dir.join("embedded_assets.rs"), code).expect("write embedded_assets.rs");

    // Compile Windows resource (icon) via windres (GNU) or rc.exe (MSVC)
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" {
        let rc_path = manifest_dir.join("assets").join("app.rc");
        let ico_path = manifest_dir.join("assets").join("icon.ico");
        println!("cargo:rerun-if-changed={}", rc_path.display());
        println!("cargo:rerun-if-changed={}", ico_path.display());

        if rc_path.exists() && ico_path.exists() {
            if target_env == "gnu" {
                let res_obj = out_dir.join("app_rc.o");
                let status = Command::new("windres")
                    .arg(&rc_path)
                    .arg("-O")
                    .arg("coff")
                    .arg("-o")
                    .arg(&res_obj)
                    .current_dir(manifest_dir.join("assets"))
                    .status();
                if let Ok(st) = status {
                    if st.success() {
                        println!("cargo:rustc-link-arg-bin=UsageWatch={}", res_obj.display());
                    }
                }
            } else if target_env == "msvc" {
                if let Some(rc_exe) = find_msvc_rc() {
                    let res_file = out_dir.join("app.res");
                    let status = Command::new(rc_exe)
                        .arg("/nologo")
                        .arg("/fo")
                        .arg(&res_file)
                        .arg(&rc_path)
                        .current_dir(manifest_dir.join("assets"))
                        .status();
                    if let Ok(st) = status {
                        if st.success() {
                            println!("cargo:rustc-link-arg-bin=UsageWatch={}", res_file.display());
                        }
                    }
                }
            }
        }
    }
}
