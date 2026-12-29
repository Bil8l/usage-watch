use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
mod win_compress {
    use std::ffi::c_void;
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

#[cfg(not(windows))]
mod unix_compress {
    #[link(name = "z")]
    extern "C" {
        fn compressBound(source_len: std::ffi::c_ulong) -> std::ffi::c_ulong;
        fn compress2(
            dest: *mut u8,
            dest_len: *mut std::ffi::c_ulong,
            source: *const u8,
            source_len: std::ffi::c_ulong,
            level: std::ffi::c_int,
        ) -> std::ffi::c_int;
    }

    pub fn compress_zlib(data: &[u8]) -> Option<Vec<u8>> {
        if data.is_empty() {
            return Some(Vec::new());
        }
        unsafe {
            let bound = compressBound(data.len() as std::ffi::c_ulong) as usize;
            let mut out = vec![0u8; bound];
            let mut dest_len = bound as std::ffi::c_ulong;
            let rc = compress2(
                out.as_mut_ptr(),
                &mut dest_len,
                data.as_ptr(),
                data.len() as std::ffi::c_ulong,
                9,
            );
            if rc != 0 {
                return None;
            }
            out.truncate(dest_len as usize);
            Some(out)
        }
    }
}

#[cfg(windows)]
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

fn build_macos_native_ui(manifest_dir: &Path, out_dir: &Path) {
    let src = manifest_dir
        .join("src")
        .join("platform")
        .join("macos")
        .join("native_ui.m");
    println!("cargo:rerun-if-changed={}", src.display());

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => panic!("Unsupported macOS arch: {}", other),
    };

    let obj = out_dir.join("uw_macos_ui.o");
    let lib = out_dir.join("libuw_macos_ui.a");

    let mut clang = Command::new("clang");
    let lab = env::var_os("UW_SPARKLE_LAB_FRAMEWORKS");
    let production = env::var_os("UW_SPARKLE_FRAMEWORKS");
    assert!(lab.is_none() || production.is_none(), "Choose one Sparkle build mode");
    if lab.is_some() {
        clang.arg("-DUW_SPARKLE_LAB");
        println!("cargo:rustc-cfg=uw_sparkle_lab");
        println!("cargo:rerun-if-changed={}", src.with_file_name("sparkle_test_driver.h").display());
    }
    if let Some(dir) = lab.or(production) {
        let dir = PathBuf::from(dir).canonicalize().expect("Sparkle lab directory");
        assert!(dir.join("Sparkle.framework/Sparkle").is_file());
        println!("cargo:rerun-if-changed={}", src.with_file_name("install.m").display());
        let bridge = src.with_file_name("sparkle.m");
        println!("cargo:rerun-if-changed={}", bridge.display());
        println!("cargo:rustc-cfg=uw_sparkle");
        println!("cargo:rustc-link-search=framework={}", dir.display());
        println!("cargo:rustc-link-lib=framework=Sparkle");
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
        clang.arg("-DUW_SPARKLE").arg("-F").arg(dir);
    }
    let status = clang
        .args([
            "-c",
            "-fobjc-arc",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Wno-deprecated-declarations",
            "-mmacosx-version-min=11.0",
            "-arch",
            arch,
        ])
        .arg(&src)
        .arg("-o")
        .arg(&obj)
        .status()
        .expect("Failed to invoke clang for macOS native UI");
    assert!(status.success(), "clang failed compiling native_ui.m");

    let ar_status = Command::new("ar")
        .arg("rcs")
        .arg(&lib)
        .arg(&obj)
        .status()
        .expect("Failed to invoke ar for macOS native UI");
    assert!(ar_status.success(), "ar failed archiving libuw_macos_ui.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=uw_macos_ui");
    println!("cargo:rustc-link-lib=framework=Cocoa");
    println!("cargo:rustc-link-lib=framework=WebKit");
    println!("cargo:rustc-link-lib=framework=CoreServices");
}

fn probe_pkg_config(pkgs: &[&str]) -> Option<(Vec<String>, Vec<String>)> {
    let cflags_out = Command::new("pkg-config")
        .arg("--cflags")
        .args(pkgs)
        .output()
        .ok()?;
    if !cflags_out.status.success() {
        return None;
    }
    let libs_out = Command::new("pkg-config")
        .arg("--libs")
        .args(pkgs)
        .output()
        .ok()?;
    if !libs_out.status.success() {
        return None;
    }
    let cflags = String::from_utf8_lossy(&cflags_out.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let libs = String::from_utf8_lossy(&libs_out.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    Some((cflags, libs))
}

fn build_linux_native_ui(manifest_dir: &Path, out_dir: &Path) {
    let src = manifest_dir
        .join("src")
        .join("platform")
        .join("linux")
        .join("native_ui.c");
    println!("cargo:rerun-if-changed={}", src.display());

    let (cflags, libs) = probe_pkg_config(&["gtk+-3.0", "webkit2gtk-4.1"])
        .or_else(|| probe_pkg_config(&["gtk+-3.0", "webkit2gtk-4.0"]))
        .expect(
            "pkg-config could not find gtk+-3.0 and webkit2gtk-4.1 (or webkit2gtk-4.0). \
             Install libgtk-3-dev and libwebkit2gtk-4.1-dev (or libwebkit2gtk-4.0-dev).",
        );

    let cc = env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let obj = out_dir.join("uw_linux_ui.o");
    let lib = out_dir.join("libuw_linux_ui.a");

    let mut cmd = Command::new(&cc);
    cmd.args(["-c", "-O2", "-fPIC", "-Wall", "-Wextra", "-Wno-deprecated-declarations"])
        .args(&cflags)
        .arg(&src)
        .arg("-o")
        .arg(&obj);
    let status = cmd
        .status()
        .expect("Failed to invoke C compiler for Linux native UI");
    assert!(status.success(), "C compiler failed compiling native_ui.c");

    let ar = env::var("AR").unwrap_or_else(|_| "ar".to_string());
    let ar_status = Command::new(&ar)
        .arg("rcs")
        .arg(&lib)
        .arg(&obj)
        .status()
        .expect("Failed to invoke ar for Linux native UI");
    assert!(ar_status.success(), "ar failed archiving libuw_linux_ui.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=uw_linux_ui");

    for flag in libs {
        if let Some(dir) = flag.strip_prefix("-L") {
            if !dir.is_empty() {
                println!("cargo:rustc-link-search=native={}", dir);
            }
        } else if let Some(l) = flag.strip_prefix("-l") {
            if !l.is_empty() {
                println!("cargo:rustc-link-lib={}", l);
            }
        }
    }
    println!("cargo:rustc-link-lib=dl");
    println!("cargo:rustc-link-lib=m");
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(uw_sparkle)");
    println!("cargo:rerun-if-env-changed=UW_SPARKLE_FRAMEWORKS");
    println!("cargo:rustc-check-cfg=cfg(uw_sparkle_lab)");
    println!("cargo:rerun-if-env-changed=UW_SPARKLE_LAB_FRAMEWORKS");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let _target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    let version = env::var("CARGO_PKG_VERSION").expect("Cargo package version");
    let repo = env::var("CARGO_PKG_REPOSITORY").unwrap_or_default();
    let support_url = env::var("UW_SUPPORT_URL").ok()
        .filter(|s| !s.chars().any(char::is_control)).unwrap_or_default();
    println!("cargo:rerun-if-env-changed=UW_REQUIRE_ABOUT_CONTROLS");
    println!("cargo:rerun-if-env-changed=UW_POSTHOG_TOKEN");
    println!("cargo:rerun-if-env-changed=UW_POSTHOG_REGION");
    if env::var("UW_REQUIRE_ABOUT_CONTROLS").as_deref() == Ok("1") {
        assert!(support_url.starts_with("https://ko-fi.com/"), "Missing Ko-fi support URL");
        assert!(matches!(env::var("UW_POSTHOG_REGION").as_deref(), Ok("EU" | "US")),
            "Missing analytics region");
        let token = env::var("UW_POSTHOG_TOKEN").unwrap_or_default();
        assert!(token.starts_with("phc_") && token.len() > 12, "Missing PostHog project token");
    }
    println!("cargo:rustc-env=UW_APP_VERSION={}", version);
    println!("cargo:rustc-env=UW_APP_REPO={}", repo);
    println!("cargo:rustc-env=UW_SUPPORT_URL={}", support_url);
    println!("cargo:rerun-if-env-changed=UW_SUPPORT_URL");

    // Pack ui/* into a single compressed blob embedded inside the executable
    let ui_dir = manifest_dir.join("ui");
    println!("cargo:rerun-if-changed={}", ui_dir.display());
    let mut files = Vec::new();
    collect_files(&ui_dir, &ui_dir, &mut files);
    for (_, p) in &files {
        println!("cargo:rerun-if-changed={}", p.display());
    }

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
    let (compressed_bytes, codec) = if target_os == "windows" {
        match win_compress::compress_lzms(&bundle_raw) {
            Some(c) if c.len() < bundle_raw.len() => (c, "lzms"),
            _ => (bundle_raw.clone(), "raw"),
        }
    } else {
        (bundle_raw.clone(), "raw")
    };
    #[cfg(not(windows))]
    let (compressed_bytes, codec) = if target_os != "windows" {
        match unix_compress::compress_zlib(&bundle_raw) {
            Some(c) if c.len() < bundle_raw.len() => (c, "zlib"),
            _ => (bundle_raw.clone(), "raw"),
        }
    } else {
        (bundle_raw.clone(), "raw")
    };

    let blob_path = out_dir.join("renderer_bundle.bin");
    fs::write(&blob_path, &compressed_bytes).expect("write renderer bundle");

    let mut code = String::new();
    code.push_str(&format!("pub const BUNDLE_CODEC: &str = {:?};\n", codec));
    code.push_str(&format!("pub const BUNDLE_RAW_LEN: usize = {};\n", raw_len));
    code.push_str(
        "pub const BUNDLE_DATA: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/renderer_bundle.bin\"));\n",
    );
    code.push_str("pub const ASSET_ENTRIES: &[(&str, &str, usize, usize)] = &[\n");
    for (rel, mime, offset, len) in &entries_meta {
        code.push_str(&format!(
            "    ({:?}, {:?}, {}, {}),\n",
            rel, mime, offset, len
        ));
    }
    code.push_str("];\n");
    fs::write(out_dir.join("embedded_assets.rs"), code).expect("write embedded_assets.rs");

    if target_os == "windows" {
        #[cfg(windows)]
        {
            let rc_path = manifest_dir.join("assets").join("app.rc");
            let ico_path = manifest_dir.join("assets").join("icon.ico");
            println!("cargo:rerun-if-changed={}", rc_path.display());
            println!("cargo:rerun-if-changed={}", ico_path.display());

            if rc_path.exists() && ico_path.exists() {
                if _target_env == "gnu" {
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
                } else if _target_env == "msvc" {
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
    } else if target_os == "macos" {
        build_macos_native_ui(&manifest_dir, &out_dir);
    } else if target_os == "linux" {
        build_linux_native_ui(&manifest_dir, &out_dir);
    }
}
